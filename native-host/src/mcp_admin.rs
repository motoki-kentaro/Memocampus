//! The MCP administration mode of the Native Host (Issue #105, Slice 2C-5):
//!
//! ```text
//! memocampus-native-host.exe --mcp-admin
//! ```
//!
//! One request on stdin, one response on stdout, then the process ends. The tray starts it for each
//! request; nothing stays running. It is the only way a process other than this executable reaches
//! the approval writers (`manage::mcp_approve`): the tray never reads or writes
//! `mcp-publications.json`, an instance's token or a key itself.
//!
//! # Who can call it
//!
//! Any local process of the same Windows user can start this executable with `--mcp-admin`, exactly
//! as it can read and write the files this mode manages. It is an interface for the tray, not an
//! authentication of the tray or of the person: nothing here proves that a request comes from the
//! tray's settings dialog, and no new boundary against code the user already runs is claimed. What
//! it does guarantee is that every change goes through the same verified writers (`grant`'s checks,
//! the lock order, the credential rules) as before, whoever asks.
//!
//! # Apart from Native Messaging
//!
//! Chrome starts the host with the caller's origin (`chrome-extension://<id>/`, and on Windows a
//! `--parent-window=<n>`), never with `--mcp-admin`. `invocation` decides before anything else
//! (before stdin is read and before the legacy publication is withdrawn): exactly the one argument
//! `--mcp-admin` is this mode; any other argument list that names it is refused (exit 2, nothing
//! read, nothing written); anything else is the Native Messaging host, unchanged. No Native
//! Messaging message reaches this module.
//!
//! # Protocol (version 1)
//!
//! The request is UTF-8 JSON, the whole of stdin up to its end (the tray closes its end after
//! writing): one object, at most `MAX_REQUEST_BYTES`, nothing after it but whitespace.
//!
//! ```json
//! { "version": 1, "requestId": "17", "op": "grant",
//!   "instanceId": "0f8fad5b-d9cb-469f-a165-70867728950e", "vaultPath": "C:\\Vaults\\p.sqlite3" }
//! ```
//!
//! - `version`: 1.
//! - `requestId`: 1 to 64 characters of `[A-Za-z0-9._-]`, echoed in the response.
//! - `op`: `status`, `grant`, `revoke` or `forget`.
//! - `instanceId`: a canonical (lower-case, hyphenated) UUID v4.
//! - `vaultPath`: an absolute path, required by `status` and `grant`, refused for `revoke` and
//!   `forget` (they name no vault). Never taken from anything else (no active vault, no
//!   environment variable).
//!
//! An unknown field, a field twice, a field of another type, `null` for a field, a second JSON
//! value or anything else after the object, bytes that are not UTF-8, or more than
//! `MAX_REQUEST_BYTES` (refused after reading at most one byte more) is an `invalid` response, and
//! nothing is done. Only a request that parsed completely reaches an operation.
//!
//! The response is one JSON object (no trailing newline), at most `MAX_RESPONSE_BYTES`:
//!
//! ```json
//! { "version": 1, "requestId": "17", "op": "grant", "instanceId": "…", "outcome": "ok",
//!   "approval": { "generation": "…", "mode": "plain" } }
//! ```
//!
//! `outcome`: `ok`; `invalid` (the request was not accepted; nothing was done); `rejected` (the
//! operation refused before it changed anything); `failed` (it did not do what was asked; `effects`
//! says what may have changed); `partial` (part of it is done; `effects` says which part). `error`
//! is a fixed code for every outcome but `ok`. `requestId`, `op` and `instanceId` are echoed when
//! they were valid, else `null`.
//!
//! # Exit codes
//!
//! 0 `ok`, 10 `invalid`, 11 `rejected`, 12 `failed`, 13 `partial` (each only after the whole
//! response was written and flushed); 2 a command line that names `--mcp-admin` wrongly (no
//! response); 14 the response could not be written (the operation may have been done). Anything
//! else (a crash, a forced end) is no answer at all. An exit code is never evidence that nothing
//! changed: only a complete response says what happened.
//!
//! # What a response never holds
//!
//! No vault token (the file identity), key, Recovery Spell, vault content or path. Only the
//! dedicated read_token operation can return an HTTP credential on its response pipe.

use crate::manage::mcp_approve::{self, ApproveError, RevokeError};
use crate::vault::Environment;
use memocampus_native_host::active_vault::{self, VaultMode};
use memocampus_native_host::mcp_publication::{self, Approval, Generation, InstanceId};
use memocampus_native_host::secure_vault::secret::VaultId;
use memocampus_native_host::secure_vault::{cipher, recovery};
use serde::{Deserialize, Deserializer, Serialize};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// The one argument of this mode.
pub const FLAG: &str = "--mcp-admin";
pub const VERSION: u64 = 1;
/// Room for the longest path Windows can name (32 767 UTF-16 units, up to 3 UTF-8 bytes each,
/// before JSON escaping of a backslash, which takes 2) and the rest of the request: 64 KiB would
/// refuse a long non-ASCII path the tray's settings accept.
pub const MAX_REQUEST_BYTES: usize = 128 * 1024;
/// Far more than any response (they hold no path): a few hundred bytes.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_REQUEST_ID: usize = 64;
/// As `manage` and the tray's settings: a path Windows can name.
const MAX_PATH_UNITS: usize = 32_767;

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_INVALID: i32 = 10;
pub const EXIT_REJECTED: i32 = 11;
pub const EXIT_FAILED: i32 = 12;
pub const EXIT_PARTIAL: i32 = 13;
pub const EXIT_OUTPUT_FAILED: i32 = 14;

/// How this process was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invocation {
    /// Chrome's (or a double-click's): the Native Messaging host, as before.
    NativeMessaging,
    /// Exactly `--mcp-admin`.
    Admin,
    /// An argument list that names this mode in any other way: refused, nothing done.
    Refused,
}

/// Decided from the arguments alone (after the program name), before anything is read.
pub fn invocation(args: impl Iterator<Item = OsString>) -> Invocation {
    let args: Vec<OsString> = args.collect();
    let names_admin = |arg: &OsString| {
        arg.to_string_lossy()
            .to_ascii_lowercase()
            .contains(&FLAG[2..])
    };
    if !args.iter().any(names_admin) {
        return Invocation::NativeMessaging;
    }
    if args.len() == 1 && args[0] == FLAG {
        Invocation::Admin
    } else {
        Invocation::Refused
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Status,
    Grant,
    Revoke,
    Forget,
    ReadToken,
    RegenerateToken,
}

impl Op {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "status" => Some(Self::Status),
            "grant" => Some(Self::Grant),
            "revoke" => Some(Self::Revoke),
            "forget" => Some(Self::Forget),
            "read_token" => Some(Self::ReadToken),
            "regenerate_token" => Some(Self::RegenerateToken),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Grant => "grant",
            Self::Revoke => "revoke",
            Self::Forget => "forget",
            Self::ReadToken => "read_token",
            Self::RegenerateToken => "regenerate_token",
        }
    }

    fn names_a_vault(self) -> bool {
        matches!(
            self,
            Self::Status | Self::Grant | Self::ReadToken | Self::RegenerateToken
        )
    }
}

/// A field that may be absent, but never `null` (`Option` would take `null` for absent).
#[derive(Debug, Default)]
struct Given(Option<String>);

impl<'de> Deserialize<'de> for Given {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Self(Some(text)))
    }
}

/// The request as written. The derived deserializer refuses an unknown field, a field twice, a
/// missing one and one of another type.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Wire {
    version: u64,
    request_id: String,
    op: String,
    instance_id: String,
    #[serde(default)]
    vault_path: Given,
    #[serde(default)]
    generation: Given,
}

/// A request that passed every check: the only thing an operation is given.
#[derive(Debug)]
struct Request {
    request_id: String,
    op: Op,
    instance: InstanceId,
    vault: Option<PathBuf>,
    generation: Option<Generation>,
}

/// Why a request was not accepted. Fixed codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invalid {
    TooLarge,
    Unreadable,
    NotUtf8,
    Malformed,
    RequestId,
    Version,
    Operation,
    InstanceId,
    VaultPathRequired,
    VaultPathUnexpected,
    VaultPath,
    Generation,
}

impl Invalid {
    fn code(self) -> &'static str {
        match self {
            Self::Generation => "generation_invalid",
            Self::TooLarge => "request_too_large",
            Self::Unreadable => "request_unreadable",
            Self::NotUtf8 => "request_not_utf8",
            Self::Malformed => "request_malformed",
            Self::RequestId => "request_id_invalid",
            Self::Version => "version_unsupported",
            Self::Operation => "operation_unknown",
            Self::InstanceId => "instance_id_invalid",
            Self::VaultPathRequired => "vault_path_required",
            Self::VaultPathUnexpected => "vault_path_unexpected",
            Self::VaultPath => "vault_path_invalid",
        }
    }
}

/// What a refused request still lets the response echo: only what was valid.
#[derive(Debug, Default)]
struct Echo {
    request_id: Option<String>,
    op: Option<Op>,
    instance: Option<InstanceId>,
}

fn valid_request_id(text: &str) -> bool {
    (1..=MAX_REQUEST_ID).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_vault_path(text: &str) -> bool {
    !text.is_empty()
        && !text.contains('\0')
        && text.encode_utf16().count() <= MAX_PATH_UNITS
        && Path::new(text).is_absolute()
}

/// Reads the request: the whole of `input` up to its end, never more than one byte beyond the
/// limit (so an oversized request is refused without being held).
fn read_request(input: &mut impl Read) -> Result<Vec<u8>, Invalid> {
    let mut bytes = Vec::new();
    input
        .take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Invalid::Unreadable)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(Invalid::TooLarge);
    }
    Ok(bytes)
}

/// Parses and checks the request, in this order: UTF-8, one JSON object of exactly the fields
/// above, the request id, the version, the operation, the instance id, the vault path.
fn parse(bytes: &[u8]) -> Result<Request, (Invalid, Echo)> {
    let refused = |invalid| (invalid, Echo::default());
    let text = std::str::from_utf8(bytes).map_err(|_| refused(Invalid::NotUtf8))?;
    // `from_str` refuses anything but whitespace after the value (a second value included).
    let wire: Wire = serde_json::from_str(text).map_err(|_| refused(Invalid::Malformed))?;
    if !valid_request_id(&wire.request_id) {
        return Err(refused(Invalid::RequestId));
    }
    let mut echo = Echo {
        request_id: Some(wire.request_id.clone()),
        ..Echo::default()
    };
    if wire.version != VERSION {
        return Err((Invalid::Version, echo));
    }
    let Some(op) = Op::parse(&wire.op) else {
        return Err((Invalid::Operation, echo));
    };
    echo.op = Some(op);
    let Some(instance) = InstanceId::parse(&wire.instance_id) else {
        return Err((Invalid::InstanceId, echo));
    };
    echo.instance = Some(instance.clone());
    let vault = match (op.names_a_vault(), wire.vault_path.0) {
        (true, None) => return Err((Invalid::VaultPathRequired, echo)),
        (false, Some(_)) => return Err((Invalid::VaultPathUnexpected, echo)),
        (false, None) => None,
        (true, Some(path)) if valid_vault_path(&path) => Some(PathBuf::from(path)),
        (true, Some(_)) => return Err((Invalid::VaultPath, echo)),
    };
    let generation = match (op, wire.generation.0) {
        (Op::RegenerateToken, Some(text)) => match Generation::parse(&text) {
            Some(generation) => Some(generation),
            None => return Err((Invalid::Generation, echo)),
        },
        (Op::RegenerateToken, None) | (_, Some(_)) => return Err((Invalid::Generation, echo)),
        (_, None) => None,
    };
    Ok(Request {
        request_id: wire.request_id,
        op,
        instance,
        vault,
        generation,
    })
}

// --- Responses -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Invalid,
    Rejected,
    Failed,
    Partial,
}

impl Outcome {
    fn exit_code(self) -> i32 {
        match self {
            Self::Ok => EXIT_OK,
            Self::Invalid => EXIT_INVALID,
            Self::Rejected => EXIT_REJECTED,
            Self::Failed => EXIT_FAILED,
            Self::Partial => EXIT_PARTIAL,
        }
    }
}

/// The instance's approval after the operation, as far as it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalEffect {
    /// As it was before (whatever it was).
    Unchanged,
    /// Recorded, with a new generation.
    Recorded,
    /// Removed.
    Removed,
    /// There was none, and there is none.
    None,
}

/// The instance's credentials (its HTTP token and tokens being written) after the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CredentialEffect {
    /// Not looked at.
    Untouched,
    /// None is left.
    Removed,
    /// Some could not be removed (they read nothing without an approval).
    Remain,
    /// Some may have been removed before the failure, or not: not known.
    Unknown,
}

/// The instance's directory (`<app>\mcp\instances\<id>`), for `forget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DirectoryEffect {
    Removed,
    /// Not (fully) removed: what is left of it is not known.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Effects {
    approval: ApprovalEffect,
    #[serde(skip_serializing_if = "Option::is_none")]
    credentials: Option<CredentialEffect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_dir: Option<DirectoryEffect>,
}

/// The instance's approval as `status` finds it, in relation to the vault the request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Relation {
    /// The instance has no approval.
    None,
    /// The identity read from the named file now (its place, its file identity, its mode and, for
    /// an encrypted vault, the vault id of its salt) is the identity the approval records. Not a
    /// statement that the vault's content is sound or can be opened, nor that a running server
    /// reads it: a server reads only under the generation it started with.
    ThisTarget,
    /// The identity read from the named file is not the approval's: another place, another file at
    /// this place, or the same file whose mode or salt has changed since.
    OtherTarget,
    /// It has an approval, but the named file's identity could not be read in full (missing,
    /// unreadable, not on a local drive, or a head that is neither a SQLite database nor a
    /// plausible encrypted vault), and its place and file identity alone do not rule it out: whether
    /// the approval names it is not known.
    TargetUnverified,
}

/// The vault the request names, as far as `status` can look at it (without opening it as a vault).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TargetState {
    Present,
    Missing,
    Unavailable,
    /// Not a path on a local drive: never looked at.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusReport {
    approval: Relation,
    /// The generation and mode of the instance's approval, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<VaultMode>,
    target: TargetState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Granted {
    generation: String,
    mode: VaultMode,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TokenReply {
    generation: String,
    bearer_token: String,
}

impl std::fmt::Debug for TokenReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenReply(..)")
    }
}

impl Drop for TokenReply {
    fn drop(&mut self) {
        // SAFETY: filling with ASCII NUL leaves the String valid UTF-8.
        let bytes = unsafe { self.bearer_token.as_bytes_mut() };
        bytes.fill(0);
        std::hint::black_box(bytes);
    }
}

/// One response. Credentials occur only in a successful read_token response.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    version: u64,
    request_id: Option<String>,
    op: Option<&'static str>,
    instance_id: Option<String>,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<StatusReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval: Option<Granted>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effects: Option<Effects>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<TokenReply>,
}

impl Response {
    fn new(echo: Echo, outcome: Outcome) -> Self {
        Self {
            version: VERSION,
            request_id: echo.request_id,
            op: echo.op.map(Op::name),
            instance_id: echo.instance.map(|id| id.as_str().to_owned()),
            outcome,
            error: None,
            status: None,
            approval: None,
            effects: None,
            token: None,
        }
    }

    fn invalid(invalid: Invalid, echo: Echo) -> Self {
        Self {
            error: Some(invalid.code()),
            ..Self::new(echo, Outcome::Invalid)
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.outcome.exit_code()
    }

    /// The bytes written to stdout: always within `MAX_RESPONSE_BYTES` (a response holds no path
    /// and no text of the request but its validated ids).
    pub fn to_bytes(&self) -> Vec<u8> {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        debug_assert!(bytes.len() <= MAX_RESPONSE_BYTES);
        bytes
    }
}

// --- Operations ----------------------------------------------------------------------------------

/// The environment of this mode: the application directory of the process (`MEMOCAMPUS_APP_DIR`,
/// else `%LOCALAPPDATA%\Memocampus`, as for the Native Messaging host), no Chrome profile, and the
/// development override `MEMOCAMPUS_DB` ignored: the vault is only ever the one the request names.
pub fn environment() -> Environment {
    Environment {
        profile_dir: None,
        db_override: None,
        ..Environment::from_process()
    }
}

/// `status`: reads the approvals (under their shared lock, as a starting server does) and looks
/// at the named file's place and identity. Creates, repairs and changes nothing: no lock file, no
/// directory, no approval, no token; the vault is not opened as a database.
fn status(app: &Path, instance: &InstanceId, target: &Path) -> Response {
    let mut response = Response::new(Echo::default(), Outcome::Ok);
    let approvals = match mcp_publication::read(app) {
        Ok(approvals) => approvals,
        Err(error) => {
            response.outcome = Outcome::Failed;
            response.error = Some(error.code());
            return response;
        }
    };
    let approval = approvals
        .into_iter()
        .find(|approval| approval.instance_id == instance.as_str());
    let (target_state, seen) = look_at(target);
    let relation = match (&approval, seen) {
        (None, _) => Relation::None,
        (Some(_), None) => Relation::TargetUnverified,
        (Some(approval), Some(seen)) => relation(approval, seen),
    };
    response.status = Some(StatusReport {
        approval: relation,
        generation: approval.as_ref().map(|a| a.generation.clone()),
        mode: approval.as_ref().map(|a| a.mode),
        target: target_state,
    });
    response
}

/// What `status` read of the named file, all through one handle: its canonical place, its file
/// identity (`vault_token`), and, when its head and length tell it, what vault it is.
struct Seen {
    path: PathBuf,
    token: String,
    /// `None`: a head that is neither the SQLite magic nor a salt of a plausibly sized file (too
    /// short, or a length no encrypted vault has).
    vault: Option<(VaultMode, Option<VaultId>)>,
}

/// The approval in relation to what was read of the file. Everything compared on the file's side
/// comes from the file: the approval's own mode and vault id are never taken as the file's.
fn relation(approval: &Approval, seen: Seen) -> Relation {
    let named = |mode, vault_id| Approval {
        vault_path: seen.path.to_string_lossy().into_owned(),
        vault_token: seen.token.clone(),
        mode,
        vault_id,
        ..approval.clone()
    };
    match seen.vault {
        // The comparison the gate makes (`Approval::same_vault`): the same place (as Windows
        // compares names), the same file identity, the same mode, the same vault id.
        Some((mode, vault_id)) => {
            if approval.same_vault(&named(mode, vault_id)) {
                Relation::ThisTarget
            } else {
                Relation::OtherTarget
            }
        }
        // What the file is cannot be told. Its place and identity are known: if they differ, it
        // is not the approved file; if they agree, the approval's own mode and id stand in only so
        // that `same_vault` compares nothing else, and the answer is "not known", never this one.
        None => {
            if approval.same_vault(&named(approval.mode, approval.vault_id)) {
                Relation::TargetUnverified
            } else {
                Relation::OtherTarget
            }
        }
    }
}

/// The named file, as far as `status` looks at it: a path not on a local drive is refused before
/// any file system call (as the gate does); otherwise the file is opened once, read-only, and its
/// identity, length and first 16 bytes are taken from that handle, by the rules `grant` uses
/// (`cipher::head_of`, `cipher::plausible_len`, `recovery::vault_id`). Nothing is written, no
/// SQLite connection is made, no key is looked at.
fn look_at(target: &Path) -> (TargetState, Option<Seen>) {
    if !mcp_publication::is_local_form(target) {
        return (TargetState::Unsupported, None);
    }
    let missing_or = |error: &io::Error| {
        if error.kind() == io::ErrorKind::NotFound {
            TargetState::Missing
        } else {
            TargetState::Unavailable
        }
    };
    let path = match mcp_publication::canonical_path(target) {
        Ok(path) => path,
        Err(error) => return (missing_or(&error), None),
    };
    if !mcp_publication::is_local_form(&path) {
        return (TargetState::Unsupported, None);
    }
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) => return (missing_or(&error), None),
    };
    let read = (|| {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let token = active_vault::vault_token_of(&file)?;
        let vault = match cipher::head_of(&mut file)? {
            cipher::Head::PlainSqlite => Some((VaultMode::Plain, None)),
            cipher::Head::Salt(salt) if cipher::plausible_len(metadata.len()) => {
                Some((VaultMode::Encrypted, Some(recovery::vault_id(&salt))))
            }
            cipher::Head::Salt(_) | cipher::Head::TooShort => None,
        };
        Ok((token, vault))
    })();
    match read {
        Ok((token, vault)) => (TargetState::Present, Some(Seen { path, token, vault })),
        Err(_) => (TargetState::Unavailable, None),
    }
}

/// `grant`: `mcp_approve::grant`, every check of it, its lock order and its credential rules.
fn grant(env: &Environment, instance: &InstanceId, target: &Path) -> Response {
    match mcp_approve::grant(env, instance, target) {
        Ok(approval) => Response {
            approval: Some(Granted {
                generation: approval.generation,
                mode: approval.mode,
            }),
            effects: Some(Effects {
                approval: ApprovalEffect::Recorded,
                credentials: None,
                instance_dir: None,
            }),
            ..Response::new(Echo::default(), Outcome::Ok)
        },
        // The writer failed: the approval was not written (the file is replaced atomically or not
        // at all), but the instance's credentials may already have been removed (they are removed
        // before the approval is written, unless it is a direct re-approval).
        Err(ApproveError::Publications(error)) => Response {
            error: Some(error.code()),
            effects: Some(Effects {
                approval: ApprovalEffect::Unchanged,
                credentials: Some(CredentialEffect::Unknown),
                instance_dir: None,
            }),
            ..Response::new(Echo::default(), Outcome::Failed)
        },
        // Every other refusal comes before the writer: nothing was changed.
        Err(error) => Response {
            error: Some(error.code()),
            effects: Some(Effects {
                approval: ApprovalEffect::Unchanged,
                credentials: Some(CredentialEffect::Untouched),
                instance_dir: None,
            }),
            ..Response::new(Echo::default(), Outcome::Rejected)
        },
    }
}

/// What `revoke` and `forget` report, from the writers' own account of each half.
fn withdrawal(result: Result<bool, RevokeError>, forget: bool) -> Response {
    let cleaned = |removed: bool| {
        if forget {
            (
                None,
                Some(if removed {
                    DirectoryEffect::Removed
                } else {
                    DirectoryEffect::Unknown
                }),
            )
        } else {
            (
                Some(if removed {
                    CredentialEffect::Removed
                } else {
                    CredentialEffect::Unknown
                }),
                None,
            )
        }
    };
    let effects = |approval, removed: bool| {
        let (credentials, instance_dir) = cleaned(removed);
        Some(Effects {
            approval,
            credentials,
            instance_dir,
        })
    };
    let reply = |outcome, error: Option<&'static str>, effects| Response {
        error,
        effects,
        ..Response::new(Echo::default(), outcome)
    };
    match result {
        Ok(had) => reply(
            Outcome::Ok,
            None,
            effects(
                if had {
                    ApprovalEffect::Removed
                } else {
                    ApprovalEffect::None
                },
                true,
            ),
        ),
        // The approval is gone (or there was none); the credentials (the directory) are not.
        Err(error @ RevokeError::Credentials) => {
            let mut effects = effects(ApprovalEffect::Removed, false);
            if let Some(effects) = &mut effects {
                if !forget {
                    effects.credentials = Some(CredentialEffect::Remain);
                }
                // "Removed" stands for "none is left", whether there was one or not: the writer
                // does not say, and either way the instance has no approval now.
            }
            reply(Outcome::Partial, Some(error.code()), effects)
        }
        // Not revoked; the credentials (the directory) removed anyway: the safe half.
        Err(
            error @ RevokeError::Approvals {
                credentials_removed: true,
                ..
            },
        ) => reply(
            Outcome::Partial,
            Some(error.code()),
            effects(ApprovalEffect::Unchanged, true),
        ),
        // Not revoked, and the credentials not (all) removed, or not tried (the lock).
        Err(error) => reply(
            Outcome::Failed,
            Some(error.code()),
            effects(ApprovalEffect::Unchanged, false),
        ),
    }
}

/// Does what `request` asks, in `env`.
fn read_token(app: &Path, instance: &InstanceId, target: &Path) -> Response {
    use mcp_publication::{GateError, ReadHold};
    let read = || -> Result<TokenReply, &'static str> {
        let gate_error = |error| match error {
            GateError::NotApproved => "not_approved",
            _ => "approval_unverified",
        };
        let hold = ReadHold::existing(app).map_err(gate_error)?;
        let approval = hold
            .approval(instance)
            .map_err(gate_error)?
            .ok_or("not_approved")?;
        let (_, seen) = look_at(target);
        match seen.map_or(Relation::TargetUnverified, |seen| relation(&approval, seen)) {
            Relation::ThisTarget => {}
            Relation::OtherTarget => return Err("target_mismatch"),
            _ => return Err("approval_unverified"),
        }
        let mut file = std::fs::File::open(instance.token_path(app))
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    "not_issued"
                } else {
                    "token_io_failed"
                }
            })?
            .take(mcp_publication::HTTP_TOKEN_FILE_LIMIT);
        let mut bytes = Vec::new();
        let token = match file.read_to_end(&mut bytes) {
            Ok(_) => mcp_publication::http_token_text(&bytes)
                .map(str::to_owned)
                .ok_or("token_file_invalid"),
            Err(_) => Err("token_io_failed"),
        };
        bytes.fill(0);
        std::hint::black_box(bytes);
        Ok(TokenReply {
            generation: approval.generation,
            bearer_token: token?,
        })
    };
    match read() {
        Ok(token) => Response {
            token: Some(token),
            ..Response::new(Echo::default(), Outcome::Ok)
        },
        Err(error) => Response {
            error: Some(error),
            ..Response::new(Echo::default(), Outcome::Rejected)
        },
    }
}

fn regenerate_token(app: &Path, request: &Request, target: &Path) -> Response {
    use std::fs::{self, File, OpenOptions};
    let reply = |outcome, error| Response {
        error,
        ..Response::new(Echo::default(), outcome)
    };
    let reject = |error| reply(Outcome::Rejected, Some(error));
    let failed = |error| reply(Outcome::Failed, Some(error));
    let unknown = || reply(Outcome::Partial, Some("token_update_unknown"));
    let Ok(hold) = mcp_publication::WriteHold::acquire(app) else {
        return reject("approval_unverified");
    };
    let Ok(approvals) = hold.approvals() else {
        return reject("approval_unverified");
    };
    let Some(approval) = approvals
        .unwrap_or_default()
        .into_iter()
        .find(|approval| approval.instance_id == request.instance.as_str())
    else {
        return reject("not_approved");
    };
    if request.generation.as_ref().map(Generation::as_str) != Some(approval.generation.as_str()) {
        return reject("approval_generation_changed");
    }
    let current_relation = || {
        look_at(target)
            .1
            .map_or(Relation::TargetUnverified, |seen| relation(&approval, seen))
    };
    match current_relation() {
        Relation::ThisTarget => {}
        Relation::OtherTarget => return reject("target_mismatch"),
        _ => return reject("approval_unverified"),
    }
    let path = request.instance.token_path(hold.app_dir());
    let directories_are_local = || {
        let mut dir = hold.app_dir().to_path_buf();
        mcp_publication::INSTANCES_DIR
            .into_iter()
            .chain([request.instance.as_str()])
            .all(|part| {
                dir.push(part);
                match fs::symlink_metadata(&dir) {
                    Ok(metadata) => metadata.is_dir() && !is_reparse_point(&metadata),
                    Err(error) => error.kind() == io::ErrorKind::NotFound,
                }
            })
    };
    if !directories_are_local() {
        return reject("token_io_failed");
    }
    let read = || -> Result<Option<TokenReply>, &'static str> {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !is_reparse_point(&metadata) => {}
            Ok(_) => return Err("token_io_failed"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("token_io_failed"),
        }
        let mut file = match File::open(&path) {
            Ok(file) => file.take(mcp_publication::HTTP_TOKEN_FILE_LIMIT),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("token_io_failed"),
        };
        let mut bytes = Vec::new();
        let result = match file.read_to_end(&mut bytes) {
            Ok(_) => mcp_publication::http_token_text(&bytes)
                .map(|text| TokenReply {
                    generation: String::new(),
                    bearer_token: text.into(),
                })
                .ok_or("token_file_invalid"),
            Err(_) => Err("token_io_failed"),
        };
        bytes.fill(0);
        std::hint::black_box(bytes);
        result.map(Some)
    };
    let previous = match read() {
        Ok(previous) => previous,
        Err(error) => return reject(error),
    };
    let mut next = match mcp_publication::generate_http_token() {
        Ok(next) => next,
        Err(_) => return failed("token_random_failed"),
    };
    // Explicitly reject the CSPRNG collision instead of publishing the old credential again.
    let result = (|| {
        if previous
            .as_ref()
            .is_some_and(|old| old.bearer_token.as_bytes() == next)
        {
            return failed("token_random_failed");
        }
        let Some(dir) = path.parent() else {
            return failed("token_io_failed");
        };
        let Ok(suffix) = getrandom::u64() else {
            return failed("token_random_failed");
        };
        let temp = dir.join(format!(
            "{}{suffix:016x}{}",
            mcp_publication::TOKEN_TEMP_PREFIX,
            mcp_publication::TOKEN_TEMP_SUFFIX
        ));
        if fs::create_dir_all(dir).is_err() {
            return failed("token_io_failed");
        }
        let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(&temp) else {
            return failed("token_io_failed");
        };
        let written = file.write_all(&next).and_then(|()| file.sync_all());
        drop(file);
        let outcome = if written.is_err() {
            failed("token_io_failed")
        } else if current_relation() != Relation::ThisTarget {
            reject("approval_unverified")
        } else if !directories_are_local() || read().as_ref() != Ok(&previous) {
            unknown()
        } else {
            let placement = if previous.is_some() {
                memocampus_native_host::policy_store::atomic_replace(&temp, &path)
            } else {
                crate::vault::rename_no_replace(&temp, &path)
            };
            if placement.is_ok() {
                reply(Outcome::Ok, None)
            } else {
                match read() {
                    Ok(Some(found)) if found.bearer_token.as_bytes() == next => {
                        reply(Outcome::Ok, None)
                    }
                    Ok(found) if found == previous => failed("token_io_failed"),
                    _ => unknown(),
                }
            }
        };
        if directories_are_local() {
            let _ = fs::remove_file(temp);
        }
        outcome
    })();
    next.fill(0);
    std::hint::black_box(next);
    result
}

fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn perform(env: &Environment, request: &Request) -> Response {
    let Some(app) = env.app_dir.as_deref() else {
        if matches!(request.op, Op::ReadToken | Op::RegenerateToken) {
            return Response {
                error: Some("token_unavailable"),
                ..Response::new(Echo::default(), Outcome::Rejected)
            };
        }
        return Response {
            error: Some(crate::vault::VaultError::AppDirUnavailable.code()),
            effects: Some(Effects {
                approval: ApprovalEffect::Unchanged,
                credentials: Some(CredentialEffect::Untouched),
                instance_dir: None,
            }),
            ..Response::new(Echo::default(), Outcome::Rejected)
        };
    };
    let target = || request.vault.as_deref().unwrap_or(Path::new(""));
    match request.op {
        Op::Status => status(app, &request.instance, target()),
        Op::Grant => grant(env, &request.instance, target()),
        Op::Revoke => withdrawal(mcp_approve::revoke(app, &request.instance), false),
        Op::Forget => withdrawal(mcp_approve::forget_instance(app, &request.instance), true),
        Op::ReadToken => read_token(app, &request.instance, target()),
        Op::RegenerateToken => regenerate_token(app, request, target()),
    }
}

/// The administration mode itself: one request from stdin, one response to stdout. The exit code.
pub fn run() -> i32 {
    let env = environment();
    let response = respond(&env, &mut io::stdin().lock());
    let mut bytes = response.to_bytes();
    let mut stdout = io::stdout().lock();
    let written = stdout.write_all(&bytes).and_then(|()| stdout.flush());
    if response.token.is_some() {
        bytes.fill(0);
        std::hint::black_box(bytes);
    }
    if written.is_err() {
        return EXIT_OUTPUT_FAILED;
    }
    response.exit_code()
}

/// One request read from `input`, answered (`run` without the process's streams). Nothing is done
/// unless the whole request was read and parsed.
pub fn respond(env: &Environment, input: &mut impl Read) -> Response {
    let parsed = read_request(input).map_err(|invalid| (invalid, Echo::default()));
    let request = match parsed.and_then(|bytes| parse(&bytes)) {
        Ok(request) => request,
        Err((invalid, echo)) => return Response::invalid(invalid, echo),
    };
    let mut response = perform(env, &request);
    response.request_id = Some(request.request_id.clone());
    response.op = Some(request.op.name());
    response.instance_id = Some(request.instance.as_str().to_owned());
    response
}

#[cfg(test)]
#[path = "mcp_admin_tests.rs"]
mod tests;
