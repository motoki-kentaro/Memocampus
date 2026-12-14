//! What the integration tests share since Issue #105: the host serves one Chrome profile per
//! process, named by the `profileScope` of a `scoped_request` wrapper, and keeps that profile's
//! config, lock, work state and start of recording in `<app>\profiles\<scope>\`.
//!
//! The tests talk to the host as the extension does: every request wrapped with the test's profile
//! (`host_capabilities` as it is), and every visit or snapshot naming the selection of the vault it
//! was accepted for. The extension learns that selection from the `policy_evaluate_batch` that
//! allowed the event; the tests read it from the profile's config just before the event is sent,
//! which is the same value. Everything stays in each test's own temporary directory.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The test's Chrome profile.
pub const SCOPE: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";
/// Another profile of the same Windows user.
pub const OTHER_SCOPE: &str = "c0ffee00-1234-4abc-8def-0123456789ab";

/// `<app>\profiles\<SCOPE>`: where the host keeps this profile's config.
pub fn profile_dir(app: &Path) -> PathBuf {
    profile_dir_of(app, SCOPE)
}

pub fn profile_dir_of(app: &Path, scope: &str) -> PathBuf {
    app.join("profiles").join(scope)
}

/// The request as the extension sends it for `scope`.
pub fn wrap(scope: &str, message: &Value) -> Value {
    if message["type"] == "host_capabilities" {
        return message.clone();
    }
    json!({ "type": "scoped_request", "profileScope": scope, "request": message })
}

/// Records that recording was started in the profile, as `policy_start` /
/// `profile_recording_start` do, at the very start of 1970 + 1 ms: every test timestamp is later.
pub fn start_recording_in(app: &Path, scope: &str) {
    let dir = profile_dir_of(app, scope);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("recording.json"), r#"{"version":1,"startedAt":1}"#).unwrap();
}

pub fn start_recording(app: &Path) {
    start_recording_in(app, SCOPE);
}

/// Records a confirmed MCP approval for the profile's active vault, in its config, as the host
/// wrote it before Issue #105 (the product refuses new approvals in Slice 1: `mcp_target_pending`).
/// For tests of what an existing approval does: withdrawal, carrying over, the gate.
pub fn confirm_publication_in(app: &Path, scope: &str) {
    use memocampus_native_host::active_vault::{self, Publication, PublicationState};
    let dir = profile_dir_of(app, scope);
    let config = active_vault::read_config(&dir)
        .unwrap()
        .expect("a selected vault");
    let token = active_vault::vault_token(Path::new(&config.active_vault)).unwrap();
    let confirmed = active_vault::Config {
        publication: Some(Publication {
            vault_token: token,
            state: PublicationState::Confirmed,
            policy_revision: Some(1),
        }),
        ..config
    };
    std::fs::write(dir.join("config.json"), confirmed.to_bytes()).unwrap();
}

pub fn confirm_publication(app: &Path) {
    confirm_publication_in(app, SCOPE);
}

/// A visit or snapshot as the extension sends it: naming the selection of the profile's vault
/// (unless the test set one, or there is none yet).
pub fn stamp(app: &Path, scope: &str, message: &Value) -> Value {
    let mut message = message.clone();
    let kind = message["type"].as_str().unwrap_or_default().to_owned();
    if kind != "visit" && kind != "tab_snapshot" {
        return message;
    }
    if message.get("selectionGeneration").is_none() {
        let config = std::fs::read(profile_dir_of(app, scope).join("config.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if let Some(generation) =
            config.and_then(|config| config["selectionGeneration"].as_str().map(str::to_owned))
        {
            message["selectionGeneration"] = generation.into();
        }
    }
    message
}

/// One host process for the profile `scope`: each message is stamped and wrapped just before it
/// is sent, and its answer read before the next one goes (as the extension does it); stops
/// sending when the host closes its output.
pub fn exchange_scoped(
    app: &Path,
    scope: &str,
    configure: impl FnOnce(&mut Command),
    messages: &[Value],
) -> Vec<Value> {
    exchange_scoped_raw(app, scope, configure, messages).0
}

/// `exchange_scoped`, also returning every byte the host wrote (to look for what must never
/// appear in it).
pub fn exchange_scoped_raw(
    app: &Path,
    scope: &str,
    configure: impl FnOnce(&mut Command),
    messages: &[Value],
) -> (Vec<Value>, Vec<u8>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memocampus-native-host"));
    command
        .env("MEMOCAMPUS_APP_DIR", app)
        .env_remove("MEMOCAMPUS_DB")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure(&mut command);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut responses = Vec::new();
    let mut raw = Vec::new();
    for message in messages {
        let body = serde_json::to_vec(&wrap(scope, &stamp(app, scope, message))).unwrap();
        if stdin.write_all(&(body.len() as u32).to_ne_bytes()).is_err()
            || stdin.write_all(&body).is_err()
        {
            break;
        }
        stdin.flush().unwrap();
        match read_frame(&mut stdout, &mut raw) {
            Some(response) => responses.push(response),
            None => break,
        }
    }
    drop(stdin);
    while let Some(response) = read_frame(&mut stdout, &mut raw) {
        responses.push(response);
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "host exited with {:?}",
        output.status
    );
    assert!(output.stderr.is_empty(), "host must not log");
    (responses, raw)
}

/// One framed message from the host (its bytes appended to `raw`), or None at its end.
pub fn read_frame(stdout: &mut impl Read, raw: &mut Vec<u8>) -> Option<Value> {
    let mut length = [0u8; 4];
    stdout.read_exact(&mut length).ok()?;
    let mut body = vec![0u8; u32::from_ne_bytes(length) as usize];
    stdout.read_exact(&mut body).ok()?;
    raw.extend_from_slice(&length);
    raw.extend_from_slice(&body);
    Some(serde_json::from_slice(&body).unwrap())
}

/// `exchange_scoped` for the test's profile.
pub fn exchange_in(
    app: &Path,
    configure: impl FnOnce(&mut Command),
    messages: &[Value],
) -> Vec<Value> {
    exchange_scoped(app, SCOPE, configure, messages)
}
