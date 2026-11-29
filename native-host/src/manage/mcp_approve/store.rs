//! The writers of `mcp-publications.json` and of what an approval's instance holds (Issue #105,
//! Slice 2A; Round 1, F-01, F-02, F-05, F-07). In the Native Host executable only.
//!
//! Every writer holds `mcp-publications.lock` exclusively (`WriteHold`) for all it does, the file
//! and the instance's token alike, so a starting MCP server (which holds it shared from the check
//! of its approval until its token exists) never sees half of it, and never makes a token or a
//! directory after a writer removed them.
//!
//! Credentials. An instance's HTTP token (`<app>\mcp\instances\<id>\http-token`, and any
//! `http-token.<random>.tmp` a crashed start left) belongs to the approval it was made under:
//! - kept only when the instance's current approval is re-granted for the very same vault (same
//!   place, identity, mode and vault id): a direct re-approval;
//! - removed by every other grant (another vault, or no current approval: a token left by a
//!   revocation whose removal failed, or by a crash, never carries over), before the approval is
//!   written, and if it cannot be removed nothing is approved;
//! - removed by a revocation, a withdrawal of every approval and a deletion of the instance.
//!
//! Partial failures. The approvals file and the token files are separate; nothing makes them change
//! together. Each order is chosen so that every intermediate state is one that is already safe:
//! - a grant removes the credentials first, then writes the file: a failure or a crash in between
//!   leaves the old approval (or none) with no token: the instance cannot authenticate until it
//!   starts again under whatever approval is there, and no credential reaches the new vault;
//! - a revocation (and a withdrawal) writes the file first, then removes the credentials: a failure
//!   or a crash in between leaves no approval and a token that reads nothing (every read needs the
//!   approval, at the generation the server started under) and that the next grant removes before
//!   it records anything. The error says which part failed (`RevokeError`), and a retry does what
//!   is left: it removes the credentials even when there is no approval left to remove;
//! - a file that is not valid is never replaced; a revocation still removes the instance's
//!   credentials (the safe side), and says that the approval could not be revoked.

use super::VerifiedTarget;
use memocampus_native_host::mcp_publication::{
    self, Approval, InstanceId, PublicationError, WriteHold, MAX_APPROVALS, TOKEN_FILE,
    TOKEN_TEMP_PREFIX, TOKEN_TEMP_SUFFIX,
};
use memocampus_native_host::policy_store::atomic_replace;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

// Test seam: makes the next write of the approvals file fail, as a full disk or a crash would.
#[cfg(test)]
thread_local! {
    pub(super) static FAIL_NEXT_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why a revocation, a withdrawal or a deletion was not fully done. Each says both parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevokeError {
    /// No approval was removed: the lock could not be taken, or the file could not be read
    /// (`Invalid`: never replaced) or written. `credentials_removed`: whether the credentials were
    /// removed anyway (never tried without the lock).
    Approvals {
        error: PublicationError,
        credentials_removed: bool,
    },
    /// Every approval meant is gone (none may have been left), but some credential is not: a token
    /// that reads nothing, removed by a retry or by the instance's next grant before it records.
    Credentials,
}

impl RevokeError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Approvals { error, .. } => error.code(),
            Self::Credentials => "mcp_credentials_remain",
        }
    }
}

/// Replaces the approvals file with `bytes`, atomically (a temporary file in the same directory,
/// then one `MoveFileExW`): a reader sees the old file or the new one, never a part.
fn write_locked(hold: &WriteHold, bytes: &[u8]) -> Result<(), PublicationError> {
    #[cfg(test)]
    if FAIL_NEXT_WRITE.with(|fail| fail.replace(false)) {
        return Err(PublicationError::Io);
    }
    let app_dir = hold.app_dir();
    let temp = app_dir.join(format!("mcp-publications.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        atomic_replace(&temp, &app_dir.join(mcp_publication::FILE_NAME))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|_| PublicationError::Io)
}

/// Whether `name` is a credential file of an instance: its token, or a token being written. ASCII
/// case is ignored, as Windows resolves names (`HTTP-TOKEN` is the token file there).
fn is_credential(name: &str) -> bool {
    let has = |at: usize, part: &str| {
        name.get(at..at + part.len())
            .is_some_and(|text| text.eq_ignore_ascii_case(part))
    };
    name.eq_ignore_ascii_case(TOKEN_FILE)
        || (name.len() > TOKEN_TEMP_PREFIX.len() + TOKEN_TEMP_SUFFIX.len()
            && has(0, TOKEN_TEMP_PREFIX)
            && has(name.len() - TOKEN_TEMP_SUFFIX.len(), TOKEN_TEMP_SUFFIX))
}

/// Removes the credential files of `instance` (only those, only in its own directory; the
/// directory itself stays). Missing is done. A directory that is a link, or a file that cannot be
/// removed, is an error: the caller then approves nothing.
fn remove_credentials(_hold: &WriteHold, instance: &InstanceId) -> Result<(), PublicationError> {
    let dir = instance.dir_in(_hold.app_dir());
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(PublicationError::Io),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(PublicationError::Io),
    }
    let mut failed = false;
    for entry in fs::read_dir(&dir).map_err(|_| PublicationError::Io)? {
        let Ok(entry) = entry else {
            failed = true;
            continue;
        };
        if !is_credential(&entry.file_name().to_string_lossy()) {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => failed = true,
        }
    }
    if failed {
        Err(PublicationError::Io)
    } else {
        Ok(())
    }
}

/// Removes the directory of `instance`, everything in it. Never follows a link out of it.
fn remove_instance_dir(hold: &WriteHold, instance: &InstanceId) -> Result<(), PublicationError> {
    match fs::remove_dir_all(instance.dir_in(hold.app_dir())) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(PublicationError::Io),
    }
}

/// Records the approval of `target` for its instance, with a new generation, replacing any
/// approval the instance had (one target per instance). The instance's credentials are kept only
/// for a direct re-approval of its current approval's very vault; otherwise they are removed first,
/// and if they cannot be, nothing is approved. Only `grant` can call this (with what it verified).
pub(super) fn record(app_dir: &Path, target: VerifiedTarget) -> Result<Approval, PublicationError> {
    let hold = WriteHold::acquire(app_dir)?;
    let mut approvals = hold.approvals()?.unwrap_or_default();
    let approved_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
        .max(1);
    let approval = Approval {
        instance_id: target.instance.as_str().to_owned(),
        vault_path: target.vault_path.to_string_lossy().into_owned(),
        vault_token: target.vault_token,
        mode: target.mode,
        vault_id: target.vault_id,
        generation: uuid::Uuid::new_v4().hyphenated().to_string(),
        approved_at,
    };
    let previous = approvals
        .iter()
        .position(|approval| approval.instance_id == target.instance.as_str());
    let keep_credentials = previous.is_some_and(|at| approvals[at].same_vault(&approval));
    if let Some(at) = previous {
        approvals.remove(at);
    }
    if approvals.len() >= MAX_APPROVALS {
        return Err(PublicationError::TooLarge);
    }
    approvals.push(approval.clone());
    // Everything that can refuse the file is checked before anything is removed.
    let bytes = mcp_publication::encode(&approvals)?;
    if !keep_credentials {
        remove_credentials(&hold, &target.instance)?;
    }
    write_locked(&hold, &bytes)?;
    Ok(approval)
}

/// Removes the approvals `remove` picks, then does `clean` for `instances`, all under one hold.
/// The number of approvals removed.
fn withdraw(
    app_dir: &Path,
    remove: impl Fn(&Approval) -> bool,
    clean: impl Fn(&WriteHold) -> Result<(), PublicationError>,
) -> Result<usize, RevokeError> {
    let hold = WriteHold::acquire(app_dir).map_err(|error| RevokeError::Approvals {
        error,
        credentials_removed: false,
    })?;
    let removed = (|| {
        let Some(mut approvals) = hold.approvals()? else {
            return Ok(0);
        };
        let before = approvals.len();
        approvals.retain(|approval| !remove(approval));
        let removed = before - approvals.len();
        if removed > 0 {
            write_locked(&hold, &mcp_publication::encode(&approvals)?)?;
        }
        Ok(removed)
    })();
    let cleaned = clean(&hold);
    match (removed, cleaned) {
        (Ok(removed), Ok(())) => Ok(removed),
        (Ok(_), Err(_)) => Err(RevokeError::Credentials),
        (Err(error), cleaned) => Err(RevokeError::Approvals {
            error,
            credentials_removed: cleaned.is_ok(),
        }),
    }
}

/// Revokes the approval of `instance` and removes its credentials. True if there was an approval.
/// No file is created for nothing.
pub(crate) fn revoke(app_dir: &Path, instance: &InstanceId) -> Result<bool, RevokeError> {
    withdraw(
        app_dir,
        |approval| approval.instance_id == instance.as_str(),
        |hold| remove_credentials(hold, instance),
    )
    .map(|removed| removed > 0)
}

/// For an instance that is deleted: its approval, then its whole directory, under one hold, so a
/// start of it can never make the directory again in between. A running server of it refuses every
/// read and every request at once; a new instance never has its id.
pub(crate) fn forget_instance(app_dir: &Path, instance: &InstanceId) -> Result<bool, RevokeError> {
    withdraw(
        app_dir,
        |approval| approval.instance_id == instance.as_str(),
        |hold| remove_instance_dir(hold, instance),
    )
    .map(|removed| removed > 0)
}

/// Removes every approval (a new policy is a new basis for what MCP may show: Issue #51, F-02),
/// then the credentials of every instance (none is approved any more, so every token left is one
/// that must not carry over). The number of approvals removed. A missing file stays missing; a file
/// that is not valid is an error and is not replaced, so the caller (the policy's initialization)
/// does not go on.
pub(crate) fn withdraw_all(app_dir: &Path) -> Result<usize, RevokeError> {
    withdraw(
        app_dir,
        |_| true,
        |hold| {
            let root = hold
                .app_dir()
                .join(mcp_publication::INSTANCES_DIR[0])
                .join(mcp_publication::INSTANCES_DIR[1]);
            let entries = match fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) => return Err(PublicationError::Io),
            };
            let mut failed = false;
            for entry in entries {
                let Ok(entry) = entry else {
                    failed = true;
                    continue;
                };
                // Only directories named as an instance; nothing else there is touched.
                if let Some(instance) = InstanceId::parse(&entry.file_name().to_string_lossy()) {
                    failed |= remove_credentials(hold, &instance).is_err();
                }
            }
            if failed {
                Err(PublicationError::Io)
            } else {
                Ok(())
            }
        },
    )
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
