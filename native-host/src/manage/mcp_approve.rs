//! Approving a vault for one MCP server instance (Issue #105, Slice 2A): the Native Host's only
//! way to record an approval. No message of the extension reaches it; since Slice 2C-5 the
//! administration mode (`memocampus-native-host.exe --mcp-admin`, `crate::mcp_admin`) calls
//! `grant`, `revoke` and `forget_instance` for the tray. Selecting a target, starting a server or
//! making its token never approves anything.
//!
//! Round 1, F-05: the writers of `mcp-publications.json` (`store`) live in this executable only,
//! not in the library the MCP server and VisibleStore link, so no other program has code that can
//! write an approval. Within this executable, `store::record` is visible to this module only and
//! takes a `VerifiedTarget`, which has private fields and is made only by `grant` after every check
//! below: no caller can record an unverified target.
//!
//! What is approved is verified first, all of it while the binding lock is held (so no vault
//! operation of any profile can reserve the file between the check and the record):
//! - the path is, as written, on a local drive (no network, device or volume path: refused before
//!   any file system call), resolves to one, and is not a work file by its name;
//! - no unfinished creation, restore or conversion of any profile reserves it, by path, identity or
//!   key (`vault::ensure_not_in_work`), crashed ones included;
//! - it opens as what it is: an encrypted vault with this user's key for its id (from its salt),
//!   not of the format before Slice B, or a plain SQLite vault; either passing the full check;
//! - its identity is the same before the check and while it is open (not replaced meanwhile);
//! - the policy is in place and stays so while the approval is written (its read lock): a policy
//!   initialization, which withdraws every approval first, never interleaves with it.
//!
//! A profile's active vault is not refused: MCP only reads, so the vault Chrome records into and an
//! earlier one may both be approved. The approval is bound to that file's identity, so a later
//! conversion, restore or replacement is another vault, never approved by this one.
//!
//! Lock order: (the caller holds no vault lock) `profile-binding.lock` → policy read lock
//! (one try, never waited for) → `mcp-publications.lock` (exclusive, waited for at most 5 s; a
//! starting MCP server holds it shared only while it checks its approval and makes its token, and
//! takes no other lock meanwhile). A policy initialization takes the policy's write lock →
//! `mcp-publications.lock` → each profile's `config.lock`, never the binding lock, and a switch
//! takes `config.lock` → `profile-binding.lock` → its fence, never the other two. No cycle: the
//! only lock taken after `mcp-publications.lock` is `config.lock`, by the initialization, and
//! nothing that holds a `config.lock` waits for `mcp-publications.lock`.

mod store;

#[allow(unused_imports)]
pub(crate) use store::{forget_instance, revoke, withdraw_all, RevokeError};

use super::encrypted::is_legacy;
use crate::location::{self, Verdict};
use crate::vault::{self, BindingLock, Environment, KeyStore, VaultError};
use memocampus_native_host::active_vault::{self, VaultMode};
use memocampus_native_host::mcp_publication::{self, Approval, InstanceId, PublicationError};
use memocampus_native_host::policy_store::{PolicyStore, StoreError};
use memocampus_native_host::secure_vault::secret::VaultId;
use memocampus_native_host::secure_vault::{cipher, recovery};
use std::path::{Path, PathBuf};

/// A vault `grant` verified, to be approved for `instance`. Its fields are private and `grant` is
/// the only code that makes one, so `store::record` can be given nothing else.
#[derive(Debug)]
pub(crate) struct VerifiedTarget {
    instance: InstanceId,
    /// Canonical.
    vault_path: PathBuf,
    vault_token: String,
    mode: VaultMode,
    vault_id: Option<VaultId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproveError {
    Vault(VaultError),
    /// The location is one a vault may not be read from (a network, device or volume path).
    LocationRejected,
    Policy(StoreError),
    Publications(PublicationError),
}

impl ApproveError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Vault(error) => error.code(),
            Self::LocationRejected => "location_rejected",
            Self::Policy(StoreError::Busy) => "policy_busy",
            Self::Policy(_) => "policy_unavailable",
            Self::Publications(error) => error.code(),
        }
    }
}

impl From<VaultError> for ApproveError {
    fn from(error: VaultError) -> Self {
        Self::Vault(error)
    }
}

// Test seam: runs between the verification and the record, while the binding lock is held.
#[cfg(test)]
thread_local! {
    static BEFORE_RECORD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Approves the vault at `path` for `instance`, after verifying it (see above). The approval has a
/// new generation; any earlier one of the instance is replaced. The instance's HTTP token is kept
/// only when its current approval names this very vault (`store::record`).
pub fn grant(
    env: &Environment,
    instance: &InstanceId,
    path: &Path,
) -> Result<Approval, ApproveError> {
    let app = env.app_dir.clone().ok_or(VaultError::AppDirUnavailable)?;
    // From the text alone, before any file system call (F-04).
    if location::is_unc(&path.to_string_lossy()) || !mcp_publication::is_local_form(path) {
        return Err(ApproveError::LocationRejected);
    }
    let target = match mcp_publication::canonical_path(path) {
        Ok(target) => target,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(VaultError::Missing.into())
        }
        Err(_) => return Err(VaultError::Io.into()),
    };
    if !mcp_publication::is_local_form(&target) {
        return Err(ApproveError::LocationRejected);
    }
    if !target.is_file() {
        return Err(VaultError::Invalid.into());
    }
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.ends_with(".partial") || name.ends_with(".pending") {
        return Err(VaultError::WorkInProgress.into());
    }
    if location::probe(&target, env.exe_dir.as_deref()).verdict == Verdict::Rejected {
        return Err(ApproveError::LocationRejected);
    }
    let binding = BindingLock::acquire(env)?;
    let (mode, vault_id) = match cipher::read_head(&target) {
        Ok(cipher::Head::Salt(salt)) if cipher::plausible_size(&target) => {
            if is_legacy(&target, &salt, &app) {
                return Err(VaultError::LegacyUnsupported.into());
            }
            (VaultMode::Encrypted, Some(recovery::vault_id(&salt)))
        }
        Ok(_) => (VaultMode::Plain, None),
        Err(_) => return Err(VaultError::Io.into()),
    };
    let token = active_vault::vault_token(&target).map_err(|_| VaultError::Io)?;
    vault::ensure_not_in_work(env, &binding, &target, vault_id)?;
    let keys = KeyStore::of(env);
    let db =
        vault::open_checked_in(&target, mode, vault_id, &keys).map_err(|failure| failure.kind)?;
    // The very file that was checked, still open: not replaced since the identity was taken.
    if active_vault::vault_token(&target).ok().as_deref() != Some(token.as_str()) {
        return Err(VaultError::Switched.into());
    }
    drop(db);
    #[cfg(test)]
    if let Some(hook) = BEFORE_RECORD.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
    let verified = VerifiedTarget {
        instance: instance.clone(),
        vault_path: target,
        vault_token: token,
        mode,
        vault_id,
    };
    let approval = PolicyStore::new(app.clone())
        .map_err(ApproveError::Policy)?
        .while_loaded(|_| store::record(&app, verified))
        .map_err(ApproveError::Policy)?
        .map_err(ApproveError::Publications)?;
    drop(binding);
    Ok(approval)
}

#[cfg(test)]
#[path = "mcp_approve_tests.rs"]
mod tests;
