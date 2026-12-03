//! Version 1 deletion intents in the application's directory. Only instance IDs are persisted.
//! Writers cooperate through an OS lock on a stable sidecar. They never rename or remove it:
//! the lock must cover the same file identity across a replacement of the JSON file.

use crate::settings::{is_instance_id, write_temp, TempFile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const STEM: &str = "tray-deletions";
const FILE_NAME: &str = "tray-deletions.json";
const LOCK_NAME: &str = "tray-deletions.lock";
const VERSION: u32 = 1;
// The settings allow 32 instances. Retain up to 1,024 intents including orphaned IDs.
const MAX_PENDING: usize = 1024;
const MAX_BYTES: u64 = 128 * 1024;

pub(crate) type Pending = BTreeSet<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadError {
    Io,
    Format,
    Version,
    InvalidId,
    Duplicate,
    TooLarge,
    TooMany,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    pending: Vec<Record>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    instance_id: String,
}

fn path(app_dir: &Path) -> PathBuf {
    app_dir.join(FILE_NAME)
}

/// None is a missing file. A present empty document stays distinct for the rename contract.
pub(crate) fn read(app_dir: &Path) -> Result<Option<Pending>, ReadError> {
    let path = path(app_dir);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // A dangling link is an unusable existing entry.
            return match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                _ => Err(ReadError::Io),
            };
        }
        Err(_) => return Err(ReadError::Io),
    };
    if !file.metadata().map_err(|_| ReadError::Io)?.is_file() {
        return Err(ReadError::Io);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadError::Io)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ReadError::TooLarge);
    }
    let document: Document = serde_json::from_slice(&bytes).map_err(|_| ReadError::Format)?;
    if document.version != VERSION {
        return Err(ReadError::Version);
    }
    if document.pending.len() > MAX_PENDING {
        return Err(ReadError::TooMany);
    }
    let mut pending = Pending::new();
    for record in document.pending {
        if !is_instance_id(&record.instance_id) {
            return Err(ReadError::InvalidId);
        }
        if !pending.insert(record.instance_id) {
            return Err(ReadError::Duplicate);
        }
    }
    Ok(Some(pending))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordOutcome {
    /// A validated existing entry or a successful write-through replacement. Only this outcome
    /// authorizes a subsequent deletion step.
    Recorded,
    InvalidId,
    Quitting,
    Busy,
    Limit,
    /// A write failed and a fresh reading still matches its basis.
    Failed,
    /// The file or writer lock is unusable, or an earlier confirmed ID disappeared externally.
    Unavailable,
    /// The basis changed, or the result of an attempted update cannot be confirmed.
    Unknown,
}

pub(crate) struct Update {
    pub outcome: RecordOutcome,
    pub observed: Option<Pending>,
}

impl Update {
    fn without_reading(outcome: RecordOutcome) -> Self {
        Self {
            outcome,
            observed: None,
        }
    }

    fn with_reading(outcome: RecordOutcome, pending: Pending) -> Self {
        Self {
            outcome,
            observed: Some(pending),
        }
    }
}

fn lock_writer(app_dir: &Path) -> Result<File, RecordOutcome> {
    fs::create_dir_all(app_dir).map_err(|_| RecordOutcome::Unavailable)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        // Prevent the sidecar from being unlinked or replaced while a writer has it open.
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options
        .open(app_dir.join(LOCK_NAME))
        .map_err(|_| RecordOutcome::Unavailable)?;
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => RecordOutcome::Busy,
        TryLockError::Error(_) => RecordOutcome::Unavailable,
    })?;
    Ok(file)
}

pub(crate) fn add(app_dir: &Path, id: &str, required: &Pending) -> Update {
    update(app_dir, id, required, |pending, id| {
        pending.insert(id.into())
    })
}

/// For 2C-6D after the server has stopped, the host has confirmed forget and settings removal
/// has succeeded. This only updates disk; it does not release the live Board's gate.
#[allow(dead_code)]
pub(crate) fn clear(app_dir: &Path, id: &str) -> RecordOutcome {
    update(app_dir, id, &Pending::new(), |pending, id| {
        pending.remove(id)
    })
    .outcome
}

fn update(
    app_dir: &Path,
    id: &str,
    required: &Pending,
    change: impl FnOnce(&mut Pending, &str) -> bool,
) -> Update {
    if !is_instance_id(id) {
        return Update::without_reading(RecordOutcome::InvalidId);
    }
    let _writer = match lock_writer(app_dir) {
        Ok(writer) => writer,
        Err(outcome) => return Update::without_reading(outcome),
    };
    let Ok(basis) = read(app_dir) else {
        return Update::without_reading(RecordOutcome::Unavailable);
    };
    let mut next = basis.clone().unwrap_or_default();
    if !required.is_subset(&next) {
        return Update::without_reading(RecordOutcome::Unavailable);
    }
    if !change(&mut next, id) {
        return Update::with_reading(RecordOutcome::Recorded, next);
    }
    if next.len() > MAX_PENDING {
        return Update::with_reading(RecordOutcome::Limit, basis.unwrap_or_default());
    }
    save(app_dir, basis, next, TempFile::place)
}

fn save(
    app_dir: &Path,
    basis: Option<Pending>,
    next: Pending,
    place: impl FnOnce(TempFile, &Path, bool) -> io::Result<()>,
) -> Update {
    let document = Document {
        version: VERSION,
        pending: next
            .iter()
            .map(|id| Record {
                instance_id: id.clone(),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec_pretty(&document).expect("only strings and a version");
    debug_assert!(bytes.len() as u64 <= MAX_BYTES);
    let Ok(temp) = write_temp(app_dir, STEM, &bytes) else {
        return after_failure(app_dir, basis);
    };
    // Compare as late as possible. Cooperative writers hold the same lock; an external editor
    // can still replace/delete the entry between this comparison and a replacement.
    if read(app_dir) != Ok(basis.clone()) {
        temp.discard();
        return Update::without_reading(RecordOutcome::Unknown);
    }
    match place(temp, &path(app_dir), basis.is_some()) {
        Ok(()) => Update::with_reading(RecordOutcome::Recorded, next),
        Err(_) => after_failure(app_dir, basis),
    }
}

fn after_failure(app_dir: &Path, basis: Option<Pending>) -> Update {
    if read(app_dir) == Ok(basis.clone()) {
        Update::with_reading(RecordOutcome::Failed, basis.unwrap_or_default())
    } else {
        // Even if a read now sees the intended bytes, it cannot confirm the failed move's
        // write-through guarantee. Keep the outcome unknown and require recovery.
        Update::without_reading(RecordOutcome::Unknown)
    }
}

#[cfg(test)]
pub(crate) mod tests;
