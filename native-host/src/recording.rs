//! Whether recording was started in this Chrome profile (Issue #105, Slice 1).
//!
//! The policy is shared by all profiles of the Windows user, but starting to record is the person's
//! decision for one profile: a profile never inherits it from another. It is kept in
//! `<profile dir>\recording.json` as `{ "version": 1, "startedAt": <ms since 1970> }`, written once
//! and never replaced. Automatic recording in a profile needs it, and nothing that happened before
//! `startedAt` is ever recorded there (the boundary of Phase 1, now per profile).
//!
//! A file that exists but cannot be read or understood is an error, never "not started" and never
//! "started": recording stops until it is resolved by hand.

use crate::vault::{self, Environment};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

pub const FILE_NAME: &str = "recording.json";
const VERSION: u32 = 1;
const MAX_BYTES: u64 = 4 * 1024;

pub const NOT_STARTED: &str = "recording_not_started";
pub const INVALID: &str = "recording_state_invalid";
pub const UNAVAILABLE: &str = "recording_state_unavailable";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    version: u32,
    started_at: u64,
}

/// This profile's start of recording, in ms since 1970; `Ok(None)` if it was never started.
pub fn started_at(env: &Environment) -> Result<Option<u64>, &'static str> {
    let dir = env.profile_dir().map_err(vault::VaultError::code)?;
    let mut file = match fs::File::open(dir.join(FILE_NAME)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE),
    };
    let mut bytes = Vec::new();
    Read::take(&mut file, MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(INVALID);
    }
    match serde_json::from_slice::<Record>(&bytes) {
        Ok(record) if record.version == VERSION && record.started_at > 0 => {
            Ok(Some(record.started_at))
        }
        _ => Err(INVALID),
    }
}

/// The start of recording, or `recording_not_started` (or the error that hides it).
pub fn require_started(env: &Environment) -> Result<u64, &'static str> {
    started_at(env)?.ok_or(NOT_STARTED)
}

/// Starts recording in this profile now, unless it was started already (then that start stays).
/// The file is complete before it gets its name, and an existing one is never replaced.
pub fn start(env: &Environment) -> Result<u64, &'static str> {
    start_at(env, None)
}

/// `start` at `at` (the policy's own start, when the first profile starts both at once: the two
/// boundaries are then one), else now.
pub fn start_at(env: &Environment, at: Option<u64>) -> Result<u64, &'static str> {
    if let Some(at) = started_at(env)? {
        return Ok(at);
    }
    let dir = env.profile_dir().map_err(vault::VaultError::code)?;
    fs::create_dir_all(dir).map_err(|_| UNAVAILABLE)?;
    let at = match at {
        Some(at) if at > 0 => at,
        _ => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| UNAVAILABLE)?
            .as_millis() as u64,
    };
    let bytes = serde_json::to_vec(&Record {
        version: VERSION,
        started_at: at,
    })
    .map_err(|_| UNAVAILABLE)?;
    let temp = dir.join(format!("{FILE_NAME}.{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(UNAVAILABLE);
    }
    match vault::rename_no_replace(&temp, &dir.join(FILE_NAME)) {
        Ok(()) => Ok(at),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            // Another request of this profile started it first: that start stands.
            if error.kind() == io::ErrorKind::AlreadyExists {
                require_started(env)
            } else {
                Err(UNAVAILABLE)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn env() -> (Environment, PathBuf) {
        let dir = std::env::temp_dir().join(format!("memocampus-rec-{}", uuid::Uuid::new_v4()));
        let env = Environment {
            app_dir: Some(dir.clone()),
            profile_dir: Some(dir.join("profile")),
            db_override: None,
            exe_dir: None,
        };
        (env, dir)
    }

    #[test]
    fn a_profile_starts_once_and_keeps_its_start() {
        let (env, dir) = env();
        assert_eq!(started_at(&env), Ok(None));
        assert_eq!(require_started(&env), Err(NOT_STARTED));
        let at = start(&env).unwrap();
        assert!(at > 0);
        assert_eq!(started_at(&env), Ok(Some(at)));
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(start(&env), Ok(at), "a second start keeps the first");
        let leftovers: Vec<_> = fs::read_dir(dir.join("profile"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from(FILE_NAME)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_record_is_an_error_never_a_state() {
        let (env, dir) = env();
        fs::create_dir_all(dir.join("profile")).unwrap();
        for text in [
            "",
            "{",
            r#"{"version":2,"startedAt":1}"#,
            r#"{"version":1,"startedAt":0}"#,
            r#"{"version":1}"#,
            r#"{"version":1,"startedAt":1,"x":1}"#,
        ] {
            fs::write(dir.join("profile").join(FILE_NAME), text).unwrap();
            assert_eq!(started_at(&env), Err(INVALID), "{text}");
            assert_eq!(start(&env), Err(INVALID), "never replaced: {text}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_a_profile_there_is_no_state() {
        let (mut env, dir) = env();
        env.profile_dir = None;
        assert_eq!(started_at(&env), Err("profile_scope_required"));
        assert_eq!(start(&env), Err("profile_scope_required"));
        assert!(!dir.exists());
    }
}
