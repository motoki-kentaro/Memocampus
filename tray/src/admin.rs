//! Asking the Native Host to administer MCP approvals (Issue #105, Slice 2C-5): the tray's side of
//! `memocampus-native-host.exe --mcp-admin` (see the host's `mcp_admin.rs` for the protocol).
//!
//! The tray makes a request, starts the host beside it for that one request, sends the request,
//! reads one answer, checks that the answer is complete, well formed and about this very request,
//! and hands a typed result to the operations thread (`controller`). It never reads or writes
//! `mcp-publications.json`, a token or a key, never decides itself whether a vault is the approved
//! one, and never retries: one request is one run of the host at most.
//!
//! What the result says, and what it cannot say:
//!
//! - `NotStarted`: the host never ran this request (it could not be started, the quit came first,
//!   or the request could not be made). Nothing was done. The host is created suspended, and only
//!   `ResumeThread` lets it run: before that point nothing can have happened.
//! - `Answered`: the host's complete answer, about this request, with an exit code that agrees with
//!   it. Its `outcome` and `effects` say what was done, in part or in whole.
//! - `Unknown`: the host ran, and what it did is not known: it may have done all, part or none of
//!   the operation (a timeout, a crash, a cut or malformed or oversized answer, an answer about
//!   another request, the quit). An exit code other than 0 never proves that nothing changed. The
//!   way back is a separate `status` request, which tells the approval as it is **now**; it never
//!   proves what an earlier request did.
//!
//! # Linearization points
//!
//! 1. *Sent*: `ResumeThread` of the suspended host succeeds. Before: `NotStarted`. After: whatever
//!    happens next, never `NotStarted`.
//! 2. *Done*: the host's own writers (`mcp-publications.json` replaced atomically, the instance's
//!    credentials removed); the tray cannot observe this point.
//! 3. *Received*: the host's stdout ended, the host exited with the code its answer implies, the
//!    answer is valid and correlates, all before the deadline and before a quit cancelled it. Only
//!    then is the result `Answered`.
//!
//! # Who may call the host
//!
//! Any process of the Windows user can start the host's administration mode, as it can read and
//! write the files it manages. Nothing here proves to the host that a request came from the tray's
//! dialog or from the person; no new boundary against local code is claimed.

use crate::settings::is_instance_id;
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The protocol version this tray speaks.
pub const PROTOCOL_VERSION: u64 = 1;
/// The host's limits (`mcp_admin::MAX_REQUEST_BYTES`, `MAX_RESPONSE_BYTES`): a request the host
/// would refuse for its size is not sent; an answer beyond the limit is not read further.
pub const MAX_REQUEST_BYTES: usize = 128 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// The whole of one request: start, send, answer, exit, counted once from the start and never
/// extended. The host's own waits are bounded well below it (the binding lock and the approvals'
/// lock 5 s each, the policy lock not waited for, a vault's busy timeout 3 s), leaving room for
/// verifying the vault (`PRAGMA quick_check`). Passing it is `Unknown(TimedOut)`.
pub const ADMIN_TIMEOUT: Duration = Duration::from_secs(20);
/// The host's executable, beside the tray's (as the installer puts them, `installer/memocampus.iss`).
pub const NATIVE_HOST_EXE: &str = "memocampus-native-host.exe";
/// The one argument of the host's administration mode.
pub const ADMIN_FLAG: &str = "--mcp-admin";
/// The host's exit codes for each outcome (`mcp_admin::EXIT_*`).
const EXIT_OK: i32 = 0;
const EXIT_INVALID: i32 = 10;
const EXIT_REJECTED: i32 = 11;
const EXIT_FAILED: i32 = 12;
const EXIT_PARTIAL: i32 = 13;
const MAX_PATH_UNITS: usize = 32_767;

/// What is asked of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminOp {
    /// Read only: the instance's approval in relation to a vault.
    Status,
    /// Approve a vault for the instance (a new generation).
    Approve,
    /// Withdraw the instance's approval and its credentials.
    Withdraw,
    /// Withdraw the approval and remove the instance's directory.
    Forget,
}

impl AdminOp {
    /// The operation's name on the wire.
    pub fn wire(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Approve => "grant",
            Self::Withdraw => "revoke",
            Self::Forget => "forget",
        }
    }

    /// Whether the request names a vault (required then, refused otherwise).
    pub fn names_a_vault(self) -> bool {
        matches!(self, Self::Status | Self::Approve)
    }

    /// Whether the operation can change anything: never retried, and its `Unknown` is a reason to
    /// look again with `Status`.
    pub fn changes_state(self) -> bool {
        !matches!(self, Self::Status)
    }
}

/// One administration request, as the UI hands it to the operations thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRequest {
    /// The UI's number for this request: unique within the tray's run, never reused. Sent as the
    /// protocol's `requestId`, and the key that ties an answer to it.
    pub id: u64,
    /// What the UI asked it for (a settings dialog's generation, say): carried through unchanged so
    /// the UI can tell whether the result still belongs to what is shown. A result whose origin is
    /// gone is still a result: what the host did stays done.
    pub origin: u64,
    pub op: AdminOp,
    pub instance_id: String,
    pub vault_path: Option<String>,
}

/// Why a request cannot be made (and so is never sent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    InstanceId,
    VaultPathRequired,
    VaultPathUnexpected,
    VaultPath,
    TooLarge,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRequest<'a> {
    version: u64,
    request_id: String,
    op: &'static str,
    instance_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<&'a str>,
}

impl AdminRequest {
    /// The request's bytes on the host's stdin, after the same checks the host makes (so a request
    /// the host would refuse is not sent at all).
    pub fn encode(&self) -> Result<Vec<u8>, RequestError> {
        self.encode_as(self.op.wire())
    }

    pub(crate) fn encode_as(&self, op: &'static str) -> Result<Vec<u8>, RequestError> {
        self.encode_with_generation(op, None)
    }

    pub(crate) fn encode_with_generation(
        &self,
        op: &'static str,
        generation: Option<&str>,
    ) -> Result<Vec<u8>, RequestError> {
        if !is_instance_id(&self.instance_id) {
            return Err(RequestError::InstanceId);
        }
        match (self.op.names_a_vault(), &self.vault_path) {
            (true, None) => return Err(RequestError::VaultPathRequired),
            (false, Some(_)) => return Err(RequestError::VaultPathUnexpected),
            (true, Some(path))
                if path.is_empty()
                    || path.contains('\0')
                    || path.encode_utf16().count() > MAX_PATH_UNITS
                    || !Path::new(path).is_absolute() =>
            {
                return Err(RequestError::VaultPath)
            }
            _ => {}
        }
        let bytes = serde_json::to_vec(&WireRequest {
            version: PROTOCOL_VERSION,
            request_id: self.id.to_string(),
            op,
            instance_id: &self.instance_id,
            vault_path: self.vault_path.as_deref(),
            generation,
        })
        .map_err(|_| RequestError::TooLarge)?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(RequestError::TooLarge);
        }
        Ok(bytes)
    }
}

// --- Results -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VaultMode {
    Plain,
    Encrypted,
}

/// The instance's approval in relation to the vault a `Status` named. `ThisTarget` says what is
/// recorded; it does not say that a running server reads the vault (a server reads only under the
/// generation it started with).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    None,
    ThisTarget,
    OtherTarget,
    TargetUnverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetState {
    Present,
    Missing,
    Unavailable,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    pub approval: Relation,
    /// The generation and mode of the instance's approval, when it has one (administrative
    /// metadata, not a credential).
    pub generation: Option<String>,
    pub mode: Option<VaultMode>,
    pub target: TargetState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalEffect {
    Unchanged,
    Recorded,
    Removed,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialEffect {
    Untouched,
    Removed,
    Remain,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryEffect {
    Removed,
    Unknown,
}

/// What the host says it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Effects {
    pub approval: ApprovalEffect,
    #[serde(default)]
    pub credentials: Option<CredentialEffect>,
    #[serde(default)]
    pub instance_dir: Option<DirectoryEffect>,
}

/// The host's complete answer about this request. `code` is the host's fixed error code, carried
/// for the log and the person; what happened is in the variant and its `effects`, never read from
/// the code's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminResult {
    Status(StatusReport),
    /// Approved, under a new generation.
    Approved {
        generation: String,
        mode: VaultMode,
    },
    /// Withdrawn (`Removed`), or there was nothing to withdraw (`None`); no credential is left.
    Withdrawn {
        approval: ApprovalEffect,
    },
    /// Forgotten: no approval, no directory left.
    Forgotten {
        approval: ApprovalEffect,
    },
    /// The operation refused before it changed anything.
    Rejected {
        code: String,
    },
    /// The operation did not do what was asked; `effects` (absent for a `Status`, which changes
    /// nothing) says what may have changed.
    Failed {
        code: String,
        effects: Option<Effects>,
    },
    /// Part of it is done; `effects` says which part.
    Partial {
        code: String,
        effects: Effects,
    },
}

/// Why a request was never run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStarted {
    /// No way to run the host here (no executable path could be made).
    Unavailable,
    /// The quit (or the session's end) came first: its cancel was linearized before the start
    /// (`CancelToken::commit_start`). Takes precedence over `TimedOut` when both hold.
    Cancelled,
    /// The request's deadline passed before the host could be let run (Round 1, S2C5-R1-04).
    TimedOut,
    ExeMissing,
    LaunchFailed,
    /// The request could not be made (`RequestError`).
    Request(RequestError),
    /// The saved settings had changed since the UI fixed the target.
    SettingsChanged,
    ControllerEnded,
}

/// Why what happened is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// The deadline passed; the host was ended.
    TimedOut,
    /// The quit (or the session's end) came while the host ran; it was ended.
    Cancelled,
    /// The host ended with an exit code that is no answer's (a crash, a forced end, a failed write
    /// of its answer).
    Crashed(i32),
    /// The answer is not valid JSON of this protocol, is cut, or holds more than one value.
    Malformed,
    /// The answer went beyond `MAX_RESPONSE_BYTES`; the host was ended.
    TooLarge,
    /// The answer is about another request (id, operation or instance).
    Mismatch,
    /// The answer is valid, but the exit code says another outcome.
    ExitMismatch,
    /// The host answered `invalid`, correlated, to a request the tray checked as the host does
    /// before sending it (Round 1, S2C5-R1-03): not what the protocol's host answers to it, so the
    /// answer is not taken as proof that nothing was done.
    UnexpectedInvalid,
    /// The host's output or its end could not be read.
    Io,
    ControllerEnded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminOutcome {
    NotStarted(NotStarted),
    Answered(AdminResult),
    Unknown(Unknown),
}

impl AdminOutcome {
    /// Whether the host may have changed something for this request: anything but a `NotStarted`,
    /// a `Rejected` answer, and the read-only `Status`. Every `Unknown` may have.
    pub fn may_have_changed(&self, op: AdminOp) -> bool {
        op.changes_state()
            && !matches!(
                self,
                Self::NotStarted(_) | Self::Answered(AdminResult::Rejected { .. })
            )
    }
}

/// What became of one request: the request itself (the answer's correlation), and its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminReport {
    pub request: AdminRequest,
    pub outcome: AdminOutcome,
}

/// What the transport saw of one run of the host (`adminproc`). `classify` makes the outcome.
#[derive(Clone, PartialEq, Eq)]
pub enum Exchange {
    NotStarted(NotStarted),
    /// The host ran, its stdout ended and it exited, all before the deadline.
    Finished {
        stdout: Vec<u8>,
        exit_code: i32,
    },
    TimedOut,
    Cancelled,
    /// More than `MAX_RESPONSE_BYTES` on stdout.
    Overflow,
    Io,
}

impl std::fmt::Debug for Exchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Finished { exit_code, .. } => f
                .debug_struct("Finished")
                .field("exit_code", exit_code)
                .finish_non_exhaustive(),
            Self::NotStarted(reason) => f.debug_tuple("NotStarted").field(reason).finish(),
            Self::TimedOut => f.write_str("TimedOut"),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Overflow => f.write_str("Overflow"),
            Self::Io => f.write_str("Io"),
        }
    }
}

// --- Validation ----------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WireStatus {
    approval: Relation,
    #[serde(default)]
    generation: Option<String>,
    #[serde(default)]
    mode: Option<VaultMode>,
    target: TargetState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WireApproved {
    generation: String,
    mode: VaultMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireOutcome {
    Ok,
    Invalid,
    Rejected,
    Failed,
    Partial,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WireResponse {
    version: u64,
    request_id: Option<String>,
    op: Option<String>,
    instance_id: Option<String>,
    outcome: WireOutcome,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    status: Option<WireStatus>,
    #[serde(default)]
    approval: Option<WireApproved>,
    #[serde(default)]
    effects: Option<Effects>,
}

fn valid_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// The outcome of one exchange for `request`. Only a complete, valid answer about this very
/// request, with the exit code its outcome implies, is `Answered`; everything after the host ran
/// that is not that is `Unknown`.
pub fn classify(request: &AdminRequest, exchange: Exchange) -> AdminOutcome {
    let (stdout, exit_code) = match exchange {
        Exchange::NotStarted(reason) => return AdminOutcome::NotStarted(reason),
        Exchange::TimedOut => return AdminOutcome::Unknown(Unknown::TimedOut),
        Exchange::Cancelled => return AdminOutcome::Unknown(Unknown::Cancelled),
        Exchange::Overflow => return AdminOutcome::Unknown(Unknown::TooLarge),
        Exchange::Io => return AdminOutcome::Unknown(Unknown::Io),
        Exchange::Finished { stdout, exit_code } => (stdout, exit_code),
    };
    let expected_exit = |outcome| match outcome {
        WireOutcome::Ok => EXIT_OK,
        WireOutcome::Invalid => EXIT_INVALID,
        WireOutcome::Rejected => EXIT_REJECTED,
        WireOutcome::Failed => EXIT_FAILED,
        WireOutcome::Partial => EXIT_PARTIAL,
    };
    if ![
        EXIT_OK,
        EXIT_INVALID,
        EXIT_REJECTED,
        EXIT_FAILED,
        EXIT_PARTIAL,
    ]
    .contains(&exit_code)
    {
        return AdminOutcome::Unknown(Unknown::Crashed(exit_code));
    }
    if stdout.len() > MAX_RESPONSE_BYTES {
        return AdminOutcome::Unknown(Unknown::TooLarge);
    }
    // Strict UTF-8, one value, nothing after it but whitespace; every field known, none twice.
    let Ok(text) = std::str::from_utf8(&stdout) else {
        return AdminOutcome::Unknown(Unknown::Malformed);
    };
    let Ok(wire) = serde_json::from_str::<WireResponse>(text) else {
        return AdminOutcome::Unknown(Unknown::Malformed);
    };
    if wire.version != PROTOCOL_VERSION {
        return AdminOutcome::Unknown(Unknown::Malformed);
    }
    // Correlation: the request id, the operation and the instance, all three, whatever the
    // outcome (Round 1, S2C5-R1-03). The tray sends only requests it checked as the host does, so
    // the host has every one of them valid to echo.
    let id = request.id.to_string();
    if wire.request_id.as_deref() != Some(id.as_str())
        || wire.op.as_deref() != Some(request.op.wire())
        || wire.instance_id.as_deref() != Some(request.instance_id.as_str())
    {
        return AdminOutcome::Unknown(Unknown::Mismatch);
    }
    // `invalid` says the host did not accept the request; to a checked request it is no answer the
    // protocol's host gives, so it is not taken as proof that nothing was done (never retried
    // either: a separate `Status` tells the approval as it is now).
    if wire.outcome == WireOutcome::Invalid {
        return AdminOutcome::Unknown(Unknown::UnexpectedInvalid);
    }
    match shape(request.op, wire) {
        Some((outcome, result)) if expected_exit(outcome) == exit_code => {
            AdminOutcome::Answered(result)
        }
        Some(_) => AdminOutcome::Unknown(Unknown::ExitMismatch),
        None => AdminOutcome::Unknown(Unknown::Malformed),
    }
}

/// The typed result, if the answer has exactly the fields its operation and outcome call for.
fn shape(op: AdminOp, wire: WireResponse) -> Option<(WireOutcome, AdminResult)> {
    let outcome = wire.outcome;
    let error = match (&wire.error, outcome) {
        (None, WireOutcome::Ok) => String::new(),
        (Some(code), outcome) if outcome != WireOutcome::Ok && valid_code(code) => code.clone(),
        _ => return None,
    };
    // A generation has the canonical UUID v4 form an instance id has.
    let generation_ok = |generation: &str| is_instance_id(generation);
    let result = match (outcome, op) {
        (WireOutcome::Ok, AdminOp::Status) => {
            let status = wire.status?;
            if wire.approval.is_some() || wire.effects.is_some() {
                return None;
            }
            let has = status.approval != Relation::None;
            if status.generation.is_some() != has || status.mode.is_some() != has {
                return None;
            }
            if status
                .generation
                .as_deref()
                .is_some_and(|g| !generation_ok(g))
            {
                return None;
            }
            // `ThisTarget` and `OtherTarget` are only known about a file that was looked at.
            if matches!(
                status.approval,
                Relation::ThisTarget | Relation::OtherTarget
            ) && status.target != TargetState::Present
            {
                return None;
            }
            AdminResult::Status(StatusReport {
                approval: status.approval,
                generation: status.generation,
                mode: status.mode,
                target: status.target,
            })
        }
        (WireOutcome::Ok, AdminOp::Approve) => {
            let approved = wire.approval?;
            let effects = wire.effects?;
            if wire.status.is_some()
                || !generation_ok(&approved.generation)
                || effects
                    != (Effects {
                        approval: ApprovalEffect::Recorded,
                        credentials: None,
                        instance_dir: None,
                    })
            {
                return None;
            }
            AdminResult::Approved {
                generation: approved.generation,
                mode: approved.mode,
            }
        }
        (WireOutcome::Ok, AdminOp::Withdraw) => {
            let effects = only_effects(&wire)?;
            if !matches!(
                effects.approval,
                ApprovalEffect::Removed | ApprovalEffect::None
            ) || effects.credentials != Some(CredentialEffect::Removed)
                || effects.instance_dir.is_some()
            {
                return None;
            }
            AdminResult::Withdrawn {
                approval: effects.approval,
            }
        }
        (WireOutcome::Ok, AdminOp::Forget) => {
            let effects = only_effects(&wire)?;
            if !matches!(
                effects.approval,
                ApprovalEffect::Removed | ApprovalEffect::None
            ) || effects.instance_dir != Some(DirectoryEffect::Removed)
                || effects.credentials.is_some()
            {
                return None;
            }
            AdminResult::Forgotten {
                approval: effects.approval,
            }
        }
        // Taken apart before (`classify`): never a result.
        (WireOutcome::Invalid, _) => return None,
        (WireOutcome::Rejected, _) => {
            if wire.status.is_some() || wire.approval.is_some() {
                return None;
            }
            // Nothing changed: an `effects` it carries must say so.
            if let Some(effects) = wire.effects {
                if effects.approval != ApprovalEffect::Unchanged
                    || !matches!(
                        effects.credentials,
                        None | Some(CredentialEffect::Untouched)
                    )
                    || effects.instance_dir.is_some()
                {
                    return None;
                }
            } else if op.changes_state() {
                return None;
            }
            AdminResult::Rejected { code: error }
        }
        (WireOutcome::Failed, _) => {
            if wire.status.is_some() || wire.approval.is_some() {
                return None;
            }
            if op.changes_state() && wire.effects.is_none() {
                return None;
            }
            AdminResult::Failed {
                code: error,
                effects: wire.effects,
            }
        }
        (WireOutcome::Partial, _) => {
            if !op.changes_state() {
                return None;
            }
            let effects = only_effects(&wire)?;
            AdminResult::Partial {
                code: error,
                effects,
            }
        }
    };
    Some((outcome, result))
}

/// `effects`, when it is the only part of the answer besides the ids, the outcome and the error.
fn only_effects(wire: &WireResponse) -> Option<Effects> {
    if wire.status.is_some() || wire.approval.is_some() {
        return None;
    }
    wire.effects
}

// --- Running ---------------------------------------------------------------------------------------

/// Set when the tray quits (or the session ends): a request not started yet is not started, and one
/// that runs is ended (`Unknown(Cancelled)`). Never reset.
///
/// # Linearization (Round 1, S2C5-R1-01)
///
/// One mutex orders the cancel and every start of the host:
///
/// - the **cancel** takes effect when `cancel` sets the flag under the mutex;
/// - a **start** takes effect when `commit_start`, under the same mutex, finds the flag clear and the
///   deadline not passed, and its `resume` (`ResumeThread` of the suspended host) succeeds.
///
/// So exactly one comes first. A cancel first: no `resume` runs afterwards, the host never runs
/// (`NotStarted(Cancelled)`). A start first: the request is sent, and the later cancel ends it
/// (`Unknown(Cancelled)`). The mutex is held for the check and the one `ResumeThread` call only (no
/// I/O, no creation, no wait, no join), and no other lock is taken under it (`winproc::SPAWN` is
/// released before), so `cancel` waits a moment at most.
///
/// What the quit itself promises is narrower: the UI's quit begins (`begin_quit`) and then cancels
/// (`quit::close_operations`); a start committed between those two points is a started request,
/// ended by the cancel like any other.
///
/// A poisoned mutex (a `resume` that panicked) counts as cancelled: no further start.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<Mutex<bool>>);

/// What `CancelToken::commit_start` decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartCommit {
    /// `resume` succeeded under the mutex: the request is sent.
    Started,
    /// The cancel came first: `resume` was not called.
    Cancelled,
    /// The deadline had passed (and no cancel): `resume` was not called.
    TimedOut,
    /// `resume` was called and failed: the host did not run.
    Failed,
}

impl CancelToken {
    pub fn cancel(&self) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().map_or(true, |cancelled| *cancelled)
    }

    /// Lets the host run, if and only if no cancel came first and `deadline` has not passed: the
    /// check and `resume` under the one mutex `cancel` takes. A cancel takes precedence over the
    /// deadline when both hold.
    pub fn commit_start(&self, deadline: Instant, resume: impl FnOnce() -> bool) -> StartCommit {
        let Ok(cancelled) = self.0.lock() else {
            return StartCommit::Cancelled;
        };
        if *cancelled {
            return StartCommit::Cancelled;
        }
        if Instant::now() >= deadline {
            return StartCommit::TimedOut;
        }
        let started = resume();
        drop(cancelled);
        if started {
            StartCommit::Started
        } else {
            StartCommit::Failed
        }
    }
}

/// Runs one request: at most one run of the host, never a retry.
pub trait AdminRunner: Send {
    fn run(&mut self, request: &AdminRequest) -> AdminOutcome;

    fn read_token(&mut self, _request: &AdminRequest) -> crate::connect::TokenOutcome {
        crate::connect::TokenOutcome::Unavailable
    }

    fn regenerate_token(
        &mut self,
        _request: &AdminRequest,
        _generation: &str,
    ) -> crate::connect::RegenerationOutcome {
        crate::connect::RegenerationOutcome::NotStarted
    }
}

// --- Correlation for the UI ------------------------------------------------------------------------

/// The UI's bookkeeping of its administration requests (for the settings dialog of a later slice):
/// ids that are never reused, the one request in flight, and which report belongs to it.
///
/// The controller may end after accepting a request but before reporting it. The tracker retains
/// that request for one late, correlated report, while refusing every new request.
#[derive(Debug, Default)]
pub struct AdminTracker {
    last_id: u64,
    pending: Option<AdminRequest>,
    sent: bool,
    controller_ended: bool,
}

/// The provisional result when the controller ends before reporting a pending request. A sent
/// request may have changed durable state; this is never a proof that it did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerEnd {
    NotSent(AdminRequest),
    Unknown(AdminRequest),
}

/// What a report is to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// The report of the request in flight, for the origin it was made for (still current).
    Current(AdminReport),
    /// The report of the request in flight, but its origin (a dialog) is gone: still a fact about
    /// what the host may have done, to be kept and shown where it applies, never dropped as if
    /// nothing happened.
    OriginGone(AdminReport),
    /// Not the request in flight (an earlier report seen again, or none was asked for): ignored.
    Stale,
}

/// Why `AdminTracker::begin` made no request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginError {
    /// One is in flight (one at a time).
    Busy,
    /// Every id has been used (Round 1, S2C5-R1-06): none is reused, none wraps to 0, so no request
    /// is made any more in this run of the tray.
    Exhausted,
    /// No further administration can be sent through this controller.
    ControllerEnded,
}

impl AdminTracker {
    /// A new request under the next id, unless one is in flight or the ids are used up. Ids start
    /// at 1 and only grow (`checked_add`: the same in debug and release builds); a refusal changes
    /// nothing, the request in flight included.
    pub fn begin(
        &mut self,
        origin: u64,
        op: AdminOp,
        instance_id: String,
        vault_path: Option<String>,
    ) -> Result<AdminRequest, BeginError> {
        if self.controller_ended {
            return Err(BeginError::ControllerEnded);
        }
        if self.pending.is_some() {
            return Err(BeginError::Busy);
        }
        let id = self.last_id.checked_add(1).ok_or(BeginError::Exhausted)?;
        self.last_id = id;
        let request = AdminRequest {
            id,
            origin,
            op,
            instance_id,
            vault_path,
        };
        self.pending = Some(request.clone());
        self.sent = false;
        Ok(request)
    }

    pub fn pending(&self) -> Option<&AdminRequest> {
        self.pending.as_ref()
    }

    /// Called only after the operations queue accepted this exact request. A duplicate or a
    /// different request cannot turn an unsent request into a possibly executed one.
    pub fn mark_sent(&mut self, request: &AdminRequest) -> bool {
        if self.controller_ended || self.pending.as_ref() != Some(request) || self.sent {
            return false;
        }
        self.sent = true;
        true
    }

    /// A locally invalid request was never queued. Free its flight without reusing its id.
    pub fn reject_unsent(&mut self, request: &AdminRequest) -> bool {
        if self.sent || self.pending.as_ref() != Some(request) {
            return false;
        }
        self.pending = None;
        true
    }

    /// Settle the display when the controller ends. Keep a sent request for one late report, since
    /// the controller can publish its answer just before its end notice is observed. Repeated end
    /// notices do not replace a later answer or change the provisional result.
    pub fn controller_ended(&mut self) -> Option<ControllerEnd> {
        if std::mem::replace(&mut self.controller_ended, true) {
            return None;
        }
        if self.sent {
            self.pending.clone().map(ControllerEnd::Unknown)
        } else {
            self.pending.take().map(ControllerEnd::NotSent)
        }
    }

    pub fn has_controller_ended(&self) -> bool {
        self.controller_ended
    }

    /// The operations thread published `report`; `current_origin` is what the UI shows now.
    pub fn deliver(&mut self, report: &AdminReport, current_origin: Option<u64>) -> Delivery {
        if self.pending.as_ref() != Some(&report.request) {
            return Delivery::Stale;
        }
        self.pending = None;
        self.sent = false;
        if current_origin == Some(report.request.origin) {
            Delivery::Current(report.clone())
        } else {
            Delivery::OriginGone(report.clone())
        }
    }
}

#[cfg(test)]
#[path = "admin_tests.rs"]
mod tests;
