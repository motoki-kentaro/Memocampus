//! MCP publication approvals (Issue #105, Slice 2A): which vault each MCP server instance may read.
//!
//! One file for the Windows user, `<app dir>\mcp-publications.json`, beside the policy and apart
//! from every Chrome profile: an approval names one MCP instance (`InstanceId`) and one vault file
//! (its canonical path, its file identity `vault_token`, its mode and, when encrypted, its vault
//! id), and carries a `generation` that is new at every grant. An instance has at most one
//! approval: it reads one target vault.
//!
//! This library module is the **reading** side only, shared by the Native Host and the MCP server
//! (through VisibleStore). It has no function that writes the file, removes a token or makes an
//! approval: those are in the Native Host's executable (`manage::mcp_approve` and its `store`), the
//! only program that links them, so neither the MCP server nor any other crate can approve a vault,
//! whatever it calls (Round 1, F-05). `encode` only turns approvals into bytes, checked as `decode`
//! checks them; it writes nothing.
//!
//! Rules:
//! - Fail closed. A missing file approves nothing; a file that cannot be read or is not exactly a
//!   file this version writes (unknown version or field, invalid id, duplicate instance or
//!   generation, missing field, too large) approves nothing either, and no writer replaces it.
//! - The reader admits a vault only when the instance's approval names this very file: the same
//!   canonical path **and** the same file identity, in the recorded mode. A replaced or copied file
//!   has a new identity and is not approved; neither is another path.
//! - A server is bound to the generation it started under (`admit_pinned`): another generation of
//!   its instance (a re-approval, even of the same vault, or an approval after a revocation) is
//!   `Superseded` for it, for ever. Only a new process, started under the new approval, reads.
//! - A read is kept only if the approval is still the same one after the read (`still_admitted`),
//!   generation included. A generation is a random UUID v4, never reused.
//! - Only a path on a local drive is ever looked at (`is_local_form`): a network, device or volume
//!   path is refused before any file system call, so a target can never make a reader reach out.
//! - Writers hold `mcp-publications.lock` exclusively (`WriteHold`) and replace the file atomically;
//!   readers hold it shared while reading. A starting server holds it shared (`ReadHold`) from the
//!   check of its approval until its token exists, so no grant, revocation or deletion of the
//!   instance can come in between (Round 1, F-02).

use crate::active_vault::{self, VaultMode};
use crate::secure_vault::secret::VaultId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const FILE_NAME: &str = "mcp-publications.json";
pub const LOCK_NAME: &str = "mcp-publications.lock";
/// Written by this version; any other is refused.
pub const VERSION: u64 = 1;
/// Far more than one person's instances; a file beyond it is not one this version writes.
pub const MAX_APPROVALS: usize = 256;
/// The largest file read, and the largest written (`encode`): one bound for both (Round 1, F-07).
pub const MAX_BYTES: u64 = 256 * 1024;
/// A writer waits this long for another writer (or a starting server) before reporting `Busy`; a
/// reader the same for a writer (which holds the lock only to write a few kilobytes).
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// `<app dir>\mcp\instances\<instance id>\`: what belongs to one MCP instance (its HTTP token).
pub const INSTANCES_DIR: [&str; 2] = ["mcp", "instances"];
/// The HTTP bearer token of one instance, in its directory.
pub const TOKEN_FILE: &str = "http-token";
pub const HTTP_TOKEN_CHARS: usize = 64;
pub const HTTP_TOKEN_FILE_LIMIT: u64 = 128;

pub fn generate_http_token() -> Result<[u8; HTTP_TOKEN_CHARS], getrandom::Error> {
    let mut random = [0u8; HTTP_TOKEN_CHARS / 2];
    getrandom::fill(&mut random)?;
    let mut token = [0; HTTP_TOKEN_CHARS];
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (pair, byte) in token
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(random.iter().copied())
    {
        pair[0] = HEX[usize::from(byte >> 4)];
        pair[1] = HEX[usize::from(byte & 0xf)];
    }
    random.fill(0);
    std::hint::black_box(random);
    Ok(token)
}

/// The HTTP credential file admits one optional LF or CRLF after the lowercase hex.
pub fn http_token_text(bytes: &[u8]) -> Option<&str> {
    let bytes = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    (bytes.len() == HTTP_TOKEN_CHARS
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)))
    .then(|| std::str::from_utf8(bytes).expect("ASCII token"))
}
/// What a token file is called while it is being written (`http-token.<random>.tmp`), before it is
/// put in place; a writer of the approvals removes these with the token.
pub const TOKEN_TEMP_PREFIX: &str = "http-token.";
pub const TOKEN_TEMP_SUFFIX: &str = ".tmp";

/// The canonical form of a version 4 UUID (lower case, hyphenated), or None.
fn canonical_v4(text: &str) -> Option<String> {
    let id = uuid::Uuid::parse_str(text).ok()?;
    let canonical = id.hyphenated().to_string();
    (id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122 && canonical == text)
        .then_some(canonical)
}

/// An MCP server instance: a routing and approval identifier, never a credential (any process of
/// the Windows user can name any id, as it can read the files). Its own name space: never a Chrome
/// profile scope, never made up by the server. Only the canonical form is accepted, so an id is one
/// directory name and can never name another path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstanceId(String);

impl InstanceId {
    pub fn parse(text: &str) -> Option<Self> {
        canonical_v4(text).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `<app_dir>\mcp\instances\<id>`.
    pub fn dir_in(&self, app_dir: &Path) -> PathBuf {
        app_dir
            .join(INSTANCES_DIR[0])
            .join(INSTANCES_DIR[1])
            .join(&self.0)
    }

    /// `<app_dir>\mcp\instances\<id>\http-token`.
    pub fn token_path(&self, app_dir: &Path) -> PathBuf {
        self.dir_in(app_dir).join(TOKEN_FILE)
    }
}

/// The generation of one approval: a random UUID v4 the Native Host draws at every grant.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Generation(String);

impl Generation {
    pub fn parse(text: &str) -> Option<Self> {
        canonical_v4(text).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One approval, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Approval {
    pub instance_id: String,
    /// Canonical (as `canonical_path` writes it) when it was approved.
    pub vault_path: String,
    /// `active_vault::vault_token` of the approved file.
    pub vault_token: String,
    pub mode: VaultMode,
    /// Required for an encrypted vault, absent for a plain one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<VaultId>,
    /// A random UUID v4, new at every grant.
    pub generation: String,
    /// Milliseconds since 1970 (informational; never what tells two approvals apart).
    pub approved_at: u64,
}

impl Approval {
    /// Whether `other` names the very vault this one names: the same place, the same file identity,
    /// the same mode and vault id. The generation and the time are not compared.
    pub fn same_vault(&self, other: &Approval) -> bool {
        same_place(&self.vault_path, &other.vault_path)
            && self.vault_token == other.vault_token
            && self.mode == other.mode
            && self.vault_id == other.vault_id
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    version: u64,
    approvals: Vec<Approval>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationError {
    /// The file or its lock cannot be read or written now.
    Io,
    /// Not a file this version writes. Never replaced.
    Invalid,
    /// Another writer (or, for a reader, a writer) holds the lock beyond the timeout.
    Busy,
    /// The approvals would not fit in `MAX_BYTES`; nothing was written.
    TooLarge,
}

impl PublicationError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Io => "mcp_publications_unavailable",
            Self::Invalid => "mcp_publications_invalid",
            Self::Busy => "mcp_publications_busy",
            Self::TooLarge => "mcp_publications_full",
        }
    }
}

fn valid(approval: &Approval) -> bool {
    InstanceId::parse(&approval.instance_id).is_some()
        && canonical_v4(&approval.generation).is_some()
        && Path::new(&approval.vault_path).is_absolute()
        && !approval.vault_path.contains('\0')
        && active_vault::is_token(&approval.vault_token)
        && (approval.mode == VaultMode::Encrypted) == approval.vault_id.is_some()
        && approval.approved_at > 0
}

/// Every approval valid, at most `MAX_APPROVALS`, no instance and no generation twice.
fn check(approvals: &[Approval]) -> Result<(), PublicationError> {
    if approvals.len() > MAX_APPROVALS || !approvals.iter().all(valid) {
        return Err(PublicationError::Invalid);
    }
    for (at, approval) in approvals.iter().enumerate() {
        let earlier = &approvals[..at];
        if earlier.iter().any(|other| {
            other.instance_id == approval.instance_id || other.generation == approval.generation
        }) {
            return Err(PublicationError::Invalid);
        }
    }
    Ok(())
}

/// Parses the file: the size, the version, then every field of every approval, then uniqueness.
pub fn decode(bytes: &[u8]) -> Result<Vec<Approval>, PublicationError> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(PublicationError::Invalid);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| PublicationError::Invalid)?;
    if value.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(PublicationError::Invalid);
    }
    let stored: Stored = serde_json::from_value(value).map_err(|_| PublicationError::Invalid)?;
    check(&stored.approvals)?;
    Ok(stored.approvals)
}

/// The bytes of a file holding `approvals`, checked as `decode` checks them, and at most
/// `MAX_BYTES` (`TooLarge` otherwise): what `decode` accepts, never more. Writes nothing.
pub fn encode(approvals: &[Approval]) -> Result<Vec<u8>, PublicationError> {
    check(approvals)?;
    let stored = Stored {
        version: VERSION,
        approvals: approvals.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&stored).map_err(|_| PublicationError::Invalid)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(PublicationError::TooLarge);
    }
    Ok(bytes)
}

/// The file's bytes; None if there is none.
fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, PublicationError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PublicationError::Io),
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(PublicationError::Invalid);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| PublicationError::Io)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PublicationError::Io)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(PublicationError::Invalid);
    }
    Ok(Some(bytes))
}

/// The approvals in `app_dir`, read by a holder of the lock (or with no lock file at all).
fn load(app_dir: &Path) -> Result<Option<Vec<Approval>>, PublicationError> {
    read_bytes(&app_dir.join(FILE_NAME))?
        .map(|bytes| decode(&bytes))
        .transpose()
}

fn lock_until(file: &File, shared: bool) -> Result<(), PublicationError> {
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        let attempt = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match attempt {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(PublicationError::Busy),
            Err(std::fs::TryLockError::Error(_)) => return Err(PublicationError::Io),
        }
    }
}

/// Every approval, for a reader. A missing file is no approval; nothing is created.
pub fn read(app_dir: &Path) -> Result<Vec<Approval>, PublicationError> {
    let lock_path = app_dir.join(LOCK_NAME);
    let _lock = match fs::symlink_metadata(&lock_path) {
        Ok(metadata) if metadata.is_file() => {
            let lock = File::open(&lock_path).map_err(|_| PublicationError::Io)?;
            lock_until(&lock, true)?;
            Some(lock)
        }
        Ok(_) => return Err(PublicationError::Invalid),
        // No writer ever ran here; the file (if any) is read as it is.
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(PublicationError::Io),
    };
    Ok(load(app_dir)?.unwrap_or_default())
}

/// The writers' lock, held exclusively: one writer at a time across processes, and no starting
/// server (`ReadHold`) meanwhile. Taking it changes nothing; only the Native Host's writers
/// (`manage::mcp_approve::store`) use it to write.
pub struct WriteHold {
    _file: File,
    app_dir: PathBuf,
}

impl WriteHold {
    /// Creates the application directory and the lock file if needed.
    pub fn acquire(app_dir: &Path) -> Result<Self, PublicationError> {
        if !app_dir.is_absolute() {
            return Err(PublicationError::Io);
        }
        fs::create_dir_all(app_dir).map_err(|_| PublicationError::Io)?;
        let path = app_dir.join(LOCK_NAME);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(PublicationError::Invalid);
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| PublicationError::Io)?;
        lock_until(&file, false)?;
        Ok(Self {
            _file: file,
            app_dir: app_dir.to_path_buf(),
        })
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    /// The approvals as a writer finds them: None if there is no file; a file that is not valid is
    /// an error, so it is never replaced.
    pub fn approvals(&self) -> Result<Option<Vec<Approval>>, PublicationError> {
        load(&self.app_dir)
    }
}

/// The lock held shared by a starting MCP server, from the check of its approval until what it
/// makes under that approval (its token) exists: no writer can grant, revoke or forget meanwhile
/// (Round 1, F-02). It reads under the lock it holds (`admit`, `confirm`), never taking it again.
pub struct ReadHold {
    _file: File,
    app_dir: PathBuf,
}

impl ReadHold {
    /// Read-only acquisition for exporting credentials. A valid writer creates this lock
    /// before publishing an approval. An orphaned ledger cannot authorize export.
    pub fn existing(app_dir: &Path) -> Result<Self, GateError> {
        if !app_dir.is_absolute() {
            return Err(GateError::Unavailable);
        }
        let path = app_dir.join(LOCK_NAME);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(GateError::Invalid),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return if load(app_dir)
                    .map_err(gate_error)?
                    .unwrap_or_default()
                    .is_empty()
                {
                    Err(GateError::NotApproved)
                } else {
                    Err(GateError::Unavailable)
                };
            }
            Err(_) => return Err(GateError::Unavailable),
        }
        let file = File::open(path).map_err(|_| GateError::Unavailable)?;
        lock_until(&file, true).map_err(gate_error)?;
        Ok(Self {
            _file: file,
            app_dir: app_dir.to_path_buf(),
        })
    }

    pub fn approval(&self, instance: &InstanceId) -> Result<Option<Approval>, GateError> {
        Ok(load(&self.app_dir)
            .map_err(gate_error)?
            .unwrap_or_default()
            .into_iter()
            .find(|approval| approval.instance_id == instance.as_str()))
    }

    /// Takes the lock shared. In an application directory that does not exist nothing is approved
    /// and nothing is created; otherwise only the lock file is created if it is missing.
    pub fn acquire(app_dir: &Path) -> Result<Self, GateError> {
        if !app_dir.is_absolute() {
            return Err(GateError::Unavailable);
        }
        let path = app_dir.join(LOCK_NAME);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(GateError::Invalid);
        }
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(GateError::NotApproved)
            }
            Err(_) => return Err(GateError::Unavailable),
        };
        lock_until(&file, true).map_err(gate_error)?;
        Ok(Self {
            _file: file,
            app_dir: app_dir.to_path_buf(),
        })
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }

    /// `admit`, under this hold.
    pub fn admit(&self, instance: &InstanceId, target: &Path) -> Result<Admitted, GateError> {
        gate(
            load(&self.app_dir).map(Option::unwrap_or_default),
            instance,
            target,
            None,
        )
    }

    /// Under this hold, the gate admits exactly what `admitted` describes (generation included):
    /// else `Switched`. What the caller then makes is made under that very approval.
    pub fn confirm(
        &self,
        instance: &InstanceId,
        target: &Path,
        admitted: &Admitted,
    ) -> Result<(), GateError> {
        match gate(
            load(&self.app_dir).map(Option::unwrap_or_default),
            instance,
            target,
            Some(&admitted.generation),
        ) {
            Ok(now) if now == *admitted => Ok(()),
            _ => Err(GateError::Switched),
        }
    }
}

/// `path` resolved by the file system, without the `\\?\` prefix `canonicalize` adds.
pub fn canonical_path(path: &Path) -> io::Result<PathBuf> {
    let resolved = fs::canonicalize(path)?;
    let text = resolved.to_string_lossy();
    Ok(match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => match text.strip_prefix(r"\\?\UNC\") {
            Some(rest) => PathBuf::from(format!(r"\\{rest}")),
            None => resolved.clone(),
        },
    })
}

/// A DOS device name (`NUL`, `CON`, `COM1`, `LPT1`, ...) as a path component, which Windows may
/// open as the device whatever directory precedes it.
fn is_device_name(component: &str) -> bool {
    let stem = component
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit())
        || matches!(
            component
                .to_uppercase()
                .split(['.', ':'])
                .next()
                .map(|stem| stem.trim_end_matches(' ')),
            Some("COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³")
        )
}

/// Whether `path` is, as written, a path on a drive letter (`C:\...` or `\\?\C:\...`) naming no
/// DOS device: decided from the text alone, before any file system call, so a UNC path
/// (`\\server\share`, `\\?\UNC\...`), a device or volume path (`\\.\...`, `\\?\GLOBALROOT\...`,
/// `\\?\Volume{...}\...`) or a device name is refused without being touched (Round 1, F-04). The
/// file system's own answer (the drive's type, junctions) is a separate check of the resolved path.
#[cfg(windows)]
pub fn is_local_form(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let on_drive = matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    on_drive
        && path.is_absolute()
        && components.all(|component| match component {
            Component::Normal(name) => !is_device_name(&name.to_string_lossy()),
            _ => true,
        })
}

/// Memocampus runs on Windows; elsewhere an absolute path is all that is asked.
#[cfg(not(windows))]
pub fn is_local_form(path: &Path) -> bool {
    path.is_absolute()
}

/// Two canonical paths name the same place: compared as Windows compares names (case-folded).
fn same_place(a: &str, b: &str) -> bool {
    let key = |text: &str| text.replace('/', "\\").to_lowercase();
    key(a) == key(b)
}

/// Why a reader may not read a vault for an instance. Fixed codes only, never a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateError {
    /// No approval of this instance for this very file.
    NotApproved,
    /// The instance is approved, but under another generation than the one this server started
    /// under: re-approved or approved again after a revocation. Final for this process.
    Superseded,
    /// The approvals file is not one this version writes.
    Invalid,
    /// The approvals, or the target file, cannot be read now.
    Unavailable,
    /// The target file does not exist.
    VaultMissing,
    /// The target is not a path on a local drive (a network, device or volume path).
    NotLocal,
    /// The approval or the file changed while a read was under way.
    Switched,
}

impl GateError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotApproved => "vault_publication_pending",
            Self::Superseded => "mcp_approval_superseded",
            Self::Invalid => "mcp_publications_invalid",
            Self::Unavailable | Self::VaultMissing => "vault_unavailable",
            Self::NotLocal => "vault_unsupported",
            Self::Switched => "vault_switched",
        }
    }
}

fn gate_error(error: PublicationError) -> GateError {
    match error {
        PublicationError::Invalid | PublicationError::TooLarge => GateError::Invalid,
        PublicationError::Io | PublicationError::Busy => GateError::Unavailable,
    }
}

/// What the gate let through: the target as approved, with the approval's generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// Canonical.
    pub path: PathBuf,
    pub mode: VaultMode,
    pub token: String,
    pub vault_id: Option<VaultId>,
    pub generation: Generation,
}

/// The gate itself, over approvals already read. Checked in this order, each failure refusing: a
/// local path as written, a valid approvals file, an approval of the instance, its generation (when
/// pinned), the target resolving to a local path, its place, its identity.
fn gate(
    approvals: Result<Vec<Approval>, PublicationError>,
    instance: &InstanceId,
    target: &Path,
    pinned: Option<&Generation>,
) -> Result<Admitted, GateError> {
    if !is_local_form(target) {
        return Err(GateError::NotLocal);
    }
    let approval = approvals
        .map_err(gate_error)?
        .into_iter()
        .find(|approval| approval.instance_id == instance.as_str())
        .ok_or(GateError::NotApproved)?;
    let generation = Generation::parse(&approval.generation).ok_or(GateError::Invalid)?;
    if pinned.is_some_and(|pinned| *pinned != generation) {
        return Err(GateError::Superseded);
    }
    let path = match canonical_path(target) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(GateError::VaultMissing)
        }
        Err(_) => return Err(GateError::Unavailable),
    };
    if !is_local_form(&path) {
        return Err(GateError::NotLocal);
    }
    if !same_place(&path.to_string_lossy(), &approval.vault_path) {
        return Err(GateError::NotApproved);
    }
    let token = match active_vault::vault_token(&path) {
        Ok(token) => token,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(GateError::VaultMissing)
        }
        Err(_) => return Err(GateError::Unavailable),
    };
    if token != approval.vault_token {
        return Err(GateError::NotApproved);
    }
    Ok(Admitted {
        path,
        mode: approval.mode,
        token,
        vault_id: approval.vault_id,
        generation,
    })
}

/// The gate for a starting MCP server: `target` (its `--vault`) may be read for `instance` only
/// while the instance's approval names this very file: the same canonical path and the same
/// identity. The generation it admits under is the one the server keeps (`admit_pinned`).
pub fn admit(app_dir: &Path, instance: &InstanceId, target: &Path) -> Result<Admitted, GateError> {
    gate(read(app_dir), instance, target, None)
}

/// The gate for a running MCP server, bound to the generation it started under: as `admit`, and an
/// approval of another generation is `Superseded`. Never adopts the current generation.
pub fn admit_pinned(
    app_dir: &Path,
    instance: &InstanceId,
    target: &Path,
    pinned: &Generation,
) -> Result<Admitted, GateError> {
    gate(read(app_dir), instance, target, Some(pinned))
}

/// After a read: the gate admits exactly the same file under exactly the same approval
/// (generation included). Anything else discards the read as `Switched`.
pub fn still_admitted(
    app_dir: &Path,
    instance: &InstanceId,
    target: &Path,
    admitted: &Admitted,
) -> Result<(), GateError> {
    match admit_pinned(app_dir, instance, target, &admitted.generation) {
        Ok(now) if now == *admitted => Ok(()),
        _ => Err(GateError::Switched),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("memocampus-mcppub-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn app(&self) -> PathBuf {
            self.0.join("app")
        }

        fn vault(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, name).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

    fn id(text: &str) -> InstanceId {
        InstanceId::parse(text).unwrap()
    }

    /// The file as a writer would leave it, approving `vault` for `instance` (this module has no
    /// writer: the Native Host's tests cover that one).
    fn approval(instance: &str, vault: &Path) -> Approval {
        Approval {
            instance_id: instance.to_owned(),
            vault_path: canonical_path(vault)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            vault_token: active_vault::vault_token(vault).unwrap(),
            mode: VaultMode::Plain,
            vault_id: None,
            generation: uuid::Uuid::new_v4().to_string(),
            approved_at: 1,
        }
    }

    fn put(app: &Path, approvals: &[Approval]) {
        fs::create_dir_all(app).unwrap();
        fs::write(app.join(FILE_NAME), encode(approvals).unwrap()).unwrap();
    }

    #[test]
    fn only_the_canonical_v4_form_is_an_instance_id() {
        assert_eq!(id(A).as_str(), A);
        for bad in [
            "",
            "0F8FAD5B-D9CB-469F-A165-70867728950E",
            "0f8fad5bd9cb469fa16570867728950e",
            "{0f8fad5b-d9cb-469f-a165-70867728950e}",
            "0f8fad5b-d9cb-169f-a165-70867728950e",
            "00000000-0000-0000-0000-000000000000",
            "..",
            "../0f8fad5b-d9cb-469f-a165-70867728950e",
            "0f8fad5b-d9cb-469f-a165-70867728950e\\..",
            " 0f8fad5b-d9cb-469f-a165-70867728950e",
        ] {
            assert_eq!(InstanceId::parse(bad), None, "{bad:?}");
            assert_eq!(Generation::parse(bad), None, "{bad:?}");
        }
        let app = Path::new("C:\\app");
        assert_eq!(
            id(A).token_path(app),
            app.join("mcp").join("instances").join(A).join("http-token")
        );
    }

    #[test]
    fn an_approval_admits_only_its_instance_and_its_very_file() {
        let dir = Dir::new();
        let app = dir.app();
        let (a, b) = (dir.vault("a.sqlite3"), dir.vault("b.sqlite3"));
        // Nothing approved, nothing created by reading.
        assert_eq!(admit(&app, &id(A), &a), Err(GateError::NotApproved));
        assert!(!app.exists());
        let approved = approval(A, &a);
        put(&app, std::slice::from_ref(&approved));
        let admitted = admit(&app, &id(A), &a).unwrap();
        assert_eq!(admitted.generation.as_str(), approved.generation);
        // Not for another instance, not for another vault.
        assert_eq!(admit(&app, &id(B), &a), Err(GateError::NotApproved));
        assert_eq!(admit(&app, &id(A), &b), Err(GateError::NotApproved));
        // Another spelling of the same file is the same file.
        let upper = PathBuf::from(a.to_string_lossy().to_uppercase());
        assert_eq!(admit(&app, &id(A), &upper).unwrap(), admitted);
        // A replaced file at the same path is another vault.
        let aside = dir.0.join("aside.sqlite3");
        fs::rename(&a, &aside).unwrap();
        assert_eq!(admit(&app, &id(A), &a), Err(GateError::VaultMissing));
        fs::copy(&aside, &a).unwrap();
        assert_eq!(admit(&app, &id(A), &a), Err(GateError::NotApproved));
        // The same file under another name (moved) is not the approved path.
        assert_eq!(admit(&app, &id(A), &aside), Err(GateError::NotApproved));
    }

    #[test]
    fn a_server_is_bound_to_its_generation_and_none_other_ever_admits_it() {
        let dir = Dir::new();
        let app = dir.app();
        let a = dir.vault("a.sqlite3");
        let first = approval(A, &a);
        put(&app, std::slice::from_ref(&first));
        let started = admit(&app, &id(A), &a).unwrap();
        assert_eq!(
            admit_pinned(&app, &id(A), &a, &started.generation).unwrap(),
            started
        );
        // The same vault approved again (another generation): superseded for the old server, which
        // never adopts the new generation; a new server admits under it.
        let again = Approval {
            generation: uuid::Uuid::new_v4().to_string(),
            ..first.clone()
        };
        put(&app, std::slice::from_ref(&again));
        assert_eq!(
            admit_pinned(&app, &id(A), &a, &started.generation),
            Err(GateError::Superseded)
        );
        assert_eq!(
            still_admitted(&app, &id(A), &a, &started),
            Err(GateError::Switched)
        );
        let restarted = admit(&app, &id(A), &a).unwrap();
        assert_eq!(restarted.generation.as_str(), again.generation);
        // Revoked: not approved; the old generation is never written again.
        put(&app, &[]);
        assert_eq!(
            admit_pinned(&app, &id(A), &a, &started.generation),
            Err(GateError::NotApproved)
        );
        // Under a hold, `confirm` is the same comparison.
        put(&app, &[again]);
        let hold = ReadHold::acquire(&app).unwrap();
        assert_eq!(hold.confirm(&id(A), &a, &restarted), Ok(()));
        assert_eq!(hold.confirm(&id(A), &a, &started), Err(GateError::Switched));
        assert_eq!(hold.admit(&id(A), &a).unwrap(), restarted);
    }

    #[test]
    fn a_damaged_file_approves_nothing() {
        let dir = Dir::new();
        let app = dir.app();
        let a = dir.vault("a.sqlite3");
        put(&app, &[approval(A, &a)]);
        let good: Value = serde_json::from_slice(&fs::read(app.join(FILE_NAME)).unwrap()).unwrap();
        let first = good["approvals"][0].clone();
        let with = |change: &dyn Fn(&mut Value)| {
            let mut value = good.clone();
            change(&mut value);
            value.to_string()
        };
        let duplicate = {
            let mut other = first.clone();
            other["generation"] = uuid::Uuid::new_v4().to_string().into();
            with(&|value| {
                value["approvals"]
                    .as_array_mut()
                    .unwrap()
                    .push(other.clone())
            })
        };
        let same_generation = {
            let mut other = first.clone();
            other["instanceId"] = B.into();
            with(&|value| {
                value["approvals"]
                    .as_array_mut()
                    .unwrap()
                    .push(other.clone())
            })
        };
        let cases = [
            "".to_owned(),
            "{".to_owned(),
            with(&|value| value["version"] = 2.into()),
            with(&|value| value["version"] = "1".into()),
            with(&|value| value["extra"] = true.into()),
            with(&|value| value["approvals"][0]["extra"] = true.into()),
            with(&|value| value["approvals"][0]["instanceId"] = "../x".into()),
            with(&|value| value["approvals"][0]["instanceId"] = A.to_uppercase().into()),
            with(&|value| value["approvals"][0]["generation"] = "1".into()),
            with(&|value| {
                value["approvals"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("generation");
            }),
            with(&|value| {
                value["approvals"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("vaultToken");
            }),
            with(&|value| value["approvals"][0]["vaultToken"] = "0".into()),
            with(&|value| value["approvals"][0]["vaultPath"] = "relative.sqlite3".into()),
            with(&|value| value["approvals"][0]["mode"] = "encrypted".into()),
            with(&|value| value["approvals"][0]["mode"] = "Plain".into()),
            with(&|value| value["approvals"][0]["approvedAt"] = 0.into()),
            duplicate,
            same_generation,
        ];
        for text in cases {
            fs::write(app.join(FILE_NAME), &text).unwrap();
            assert_eq!(admit(&app, &id(A), &a), Err(GateError::Invalid), "{text}");
            assert_eq!(
                ReadHold::acquire(&app).unwrap().admit(&id(A), &a),
                Err(GateError::Invalid),
                "{text}"
            );
        }
        // A directory where the file belongs: nothing either.
        fs::remove_file(app.join(FILE_NAME)).unwrap();
        fs::create_dir(app.join(FILE_NAME)).unwrap();
        assert_eq!(admit(&app, &id(A), &a), Err(GateError::Invalid));
    }

    #[test]
    fn what_is_encoded_is_what_decodes_and_never_more_than_is_read() {
        let dir = Dir::new();
        let a = dir.vault("a.sqlite3");
        let one = approval(A, &a);
        assert_eq!(
            decode(&encode(std::slice::from_ref(&one)).unwrap()).unwrap(),
            std::slice::from_ref(&one)
        );
        // What `decode` refuses, `encode` refuses: a duplicate instance, an invalid approval.
        let twice = Approval {
            generation: uuid::Uuid::new_v4().to_string(),
            ..one.clone()
        };
        assert_eq!(
            encode(&[one.clone(), twice]),
            Err(PublicationError::Invalid)
        );
        let bad = Approval {
            approved_at: 0,
            ..one.clone()
        };
        assert_eq!(encode(&[bad]), Err(PublicationError::Invalid));
        // F-07: exactly MAX_BYTES is written and read; one byte more is refused by both.
        let padded = |extra: usize| {
            let mut long = one.clone();
            long.vault_path = format!("{}{}", one.vault_path, "x".repeat(extra));
            long
        };
        let base = encode(&[padded(0)]).unwrap().len();
        let exact = MAX_BYTES as usize - base;
        let at_limit = encode(&[padded(exact)]).unwrap();
        assert_eq!(at_limit.len() as u64, MAX_BYTES);
        assert_eq!(decode(&at_limit).unwrap(), [padded(exact)]);
        assert_eq!(
            encode(&[padded(exact + 1)]),
            Err(PublicationError::TooLarge)
        );
        let mut over = at_limit.clone();
        over.push(b' ');
        assert_eq!(decode(&over), Err(PublicationError::Invalid));
        // Both bounds hold: more approvals than MAX_APPROVALS, however small, are refused.
        let many: Vec<Approval> = (0..=MAX_APPROVALS)
            .map(|_| Approval {
                instance_id: uuid::Uuid::new_v4().to_string(),
                generation: uuid::Uuid::new_v4().to_string(),
                ..one.clone()
            })
            .collect();
        assert_eq!(encode(&many), Err(PublicationError::Invalid));
        assert!(encode(&many[..MAX_APPROVALS]).is_ok());
    }

    #[test]
    fn a_hold_creates_no_directory_and_excludes_writers() {
        let dir = Dir::new();
        let app = dir.app();
        assert!(matches!(
            ReadHold::acquire(&app),
            Err(GateError::NotApproved)
        ));
        assert!(!app.exists(), "no directory is made for a start");
        let writer = WriteHold::acquire(&app).unwrap();
        assert!(writer.approvals().unwrap().is_none());
        drop(writer);
        let held = ReadHold::acquire(&app).unwrap();
        // Shared holders together; a writer only after the last one let go.
        let other = ReadHold::acquire(&app).unwrap();
        // Deterministic: while a start holds it, the lock cannot be taken exclusively.
        let probe = File::open(app.join(LOCK_NAME)).unwrap();
        assert!(matches!(
            probe.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| WriteHold::acquire(&app).map(|_| ()));
            assert!(!waiting.is_finished(), "never while a start holds the lock");
            drop(other);
            drop(held);
            assert_eq!(waiting.join().unwrap(), Ok(()));
        });
    }

    #[test]
    #[cfg(windows)]
    fn only_a_drive_path_is_looked_at() {
        for good in [
            r"C:\v.sqlite3",
            r"c:\Users\x\v.sqlite3",
            r"\\?\C:\Users\x\v.sqlite3",
            r"C:\dir.with.dots\v.sqlite3",
            r"C:\console\v.sqlite3",
            r"C:\com10\v.sqlite3",
        ] {
            assert!(is_local_form(Path::new(good)), "{good}");
        }
        for bad in [
            r"\\server\share\v.sqlite3",
            r"//server/share/v.sqlite3",
            r"\\?\UNC\server\share\v.sqlite3",
            r"\\.\C:\v.sqlite3",
            r"\\.\pipe\x",
            r"\\?\GLOBALROOT\Device\Mup\server\share\v.sqlite3",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\v.sqlite3",
            r"C:v.sqlite3",
            r"\v.sqlite3",
            r"v.sqlite3",
            r"C:\x\NUL",
            r"C:\x\nul.sqlite3",
            r"C:\x\COM1",
            r"C:\x\lpt9.txt",
            r"C:\x\CON ",
            r"C:\x\CONIN$",
            r"C:\x\COM¹",
            r"C:\x\COM² ",
            r"C:\x\lpt³ .txt",
        ] {
            assert!(!is_local_form(Path::new(bad)), "{bad}");
        }
        // Refused by the gate before the approvals or the target are looked at.
        let dir = Dir::new();
        assert_eq!(
            admit(
                &dir.app(),
                &id(A),
                Path::new(r"\\unreachable.invalid\share\v.sqlite3")
            ),
            Err(GateError::NotLocal)
        );
    }
}
