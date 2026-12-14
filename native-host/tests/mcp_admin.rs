//! Issue #105, Slice 2C-5: the administration mode of the real host binary
//! (`memocampus-native-host.exe --mcp-admin`), and its separation from Native Messaging. Every test
//! uses its own temporary directory as `MEMOCAMPUS_APP_DIR` (and as `LOCALAPPDATA`, so that nothing
//! can fall back to the user's): no user data is touched.

mod common;

use memocampus_native_host::mcp_publication::{admit, InstanceId, FILE_NAME};
use memocampus_native_host::policy_store::PolicyStore;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const HOST: &str = env!("CARGO_BIN_EXE_memocampus-native-host");
const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-admin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn app(&self) -> PathBuf {
        self.0.join("app")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn isolated(command: &mut Command, tmp: &TempDir) {
    command
        .env("MEMOCAMPUS_APP_DIR", tmp.app())
        .env("LOCALAPPDATA", tmp.0.join("localappdata"))
        .env_remove("MEMOCAMPUS_DB");
}

/// One run of the administration mode: `args`, `input` on stdin (then closed). Exit code, stdout,
/// stderr.
fn run(
    tmp: &TempDir,
    args: &[&str],
    input: &[u8],
    configure: impl FnOnce(&mut Command),
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut command = Command::new(HOST);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    isolated(&mut command, tmp);
    configure(&mut command);
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // A host that does not read (a refused command line) may close its end first.
    let _ = stdin.write_all(input);
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    (output.status.code().unwrap(), output.stdout, output.stderr)
}

fn admin(tmp: &TempDir, request: &Value) -> (i32, Value) {
    admin_with(tmp, request, |_| {})
}

fn admin_with(
    tmp: &TempDir,
    request: &Value,
    configure: impl FnOnce(&mut Command),
) -> (i32, Value) {
    let (code, stdout, stderr) = run(
        tmp,
        &["--mcp-admin"],
        request.to_string().as_bytes(),
        configure,
    );
    assert!(stderr.is_empty(), "nothing on stderr");
    assert!(!stdout.ends_with(b"\n"), "exactly the object");
    (code, serde_json::from_slice(&stdout).unwrap())
}

fn request(op: &str, vault: Option<&Path>) -> Value {
    let mut request = json!({ "version": 1, "requestId": "42", "op": op, "instanceId": A });
    if let Some(vault) = vault {
        request["vaultPath"] = vault.to_string_lossy().into_owned().into();
    }
    request
}

/// A plain vault, made as the host makes one.
fn vault(tmp: &TempDir, name: &str) -> PathBuf {
    let path = tmp.0.join(name);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!(
        "BEGIN; {} COMMIT;",
        memocampus_native_host::schema::create_sql()
    ))
    .unwrap();
    path
}

fn init_policy(tmp: &TempDir) {
    PolicyStore::new(tmp.app()).unwrap().initialize().unwrap();
}

#[test]
fn the_administration_mode_answers_one_request_and_exits_with_its_outcome() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let (code, reply) = admin(&tmp, &request("status", Some(&x)));
    assert_eq!(code, 0);
    assert_eq!(
        reply,
        json!({ "version": 1, "requestId": "42", "op": "status", "instanceId": A, "outcome": "ok",
                "status": { "approval": "none", "target": "present" } })
    );
    let (code, granted) = admin(&tmp, &request("grant", Some(&x)));
    assert_eq!(code, 0, "{granted}");
    let generation = granted["approval"]["generation"].as_str().unwrap();
    let admitted = admit(&tmp.app(), &InstanceId::parse(A).unwrap(), &x).unwrap();
    assert_eq!(admitted.generation.as_str(), generation);
    let (code, status) = admin(&tmp, &request("status", Some(&x)));
    assert_eq!(code, 0);
    assert_eq!(status["status"]["approval"], "this_target");
    assert_eq!(status["status"]["generation"], generation);
    let credential = InstanceId::parse(A).unwrap().token_path(&tmp.app());
    let (code, missing) = admin(&tmp, &request("read_token", Some(&x)));
    assert_eq!(code, 11);
    assert_eq!(missing["error"], "not_issued");
    assert!(!credential.exists());
    let material = "b".repeat(64);
    std::fs::create_dir_all(credential.parent().unwrap()).unwrap();
    std::fs::write(&credential, &material).unwrap();
    let (code, exported) = admin(&tmp, &request("read_token", Some(&x)));
    assert_eq!(code, 0);
    assert_eq!(exported["instanceId"], A);
    assert_eq!(exported["token"]["generation"], generation);
    assert!(exported["token"]["bearerToken"].as_str() == Some(material.as_str()));
    let (_, status) = admin(&tmp, &request("status", Some(&x)));
    assert!(!status.to_string().contains(&material));
    assert!(std::fs::read_to_string(&credential).unwrap() == material);
    // Each outcome has its exit code.
    let (code, reply) = admin(&tmp, &json!({ "version": 2 }));
    assert_eq!((code, reply["outcome"].as_str()), (10, Some("invalid")));
    let (code, reply) = admin(&tmp, &request("grant", Some(&tmp.0.join("none.sqlite3"))));
    assert_eq!((code, reply["outcome"].as_str()), (11, Some("rejected")));
    std::fs::write(tmp.app().join(FILE_NAME), "{").unwrap();
    let (code, reply) = admin(&tmp, &request("status", Some(&x)));
    assert_eq!((code, reply["outcome"].as_str()), (12, Some("failed")));
    let (code, reply) = admin(&tmp, &request("revoke", None));
    assert_eq!((code, reply["outcome"].as_str()), (13, Some("partial")));
}

#[test]
fn regeneration_changes_only_the_approved_instances_token() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let alien = vault(&tmp, "other.sqlite3");
    let vault = vault(&tmp, "regenerate.sqlite3");
    let other_id = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    let path = |id| InstanceId::parse(id).unwrap().token_path(&tmp.app());
    let old = "a".repeat(64);
    let other = "b".repeat(64);
    let (code, approved) = admin(&tmp, &request("grant", Some(&vault)));
    assert_eq!(code, 0);
    let generation = approved["approval"]["generation"].as_str().unwrap();
    let mut other_request = request("grant", Some(&vault));
    other_request["instanceId"] = json!(other_id);
    assert_eq!(admin(&tmp, &other_request).0, 0);
    for (id, value) in [(A, &old), (other_id, &other)] {
        let path = path(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value).unwrap();
    }
    let ledger = std::fs::read(tmp.app().join(FILE_NAME)).unwrap();
    let mut regenerate = request("regenerate_token", Some(&vault));
    assert_eq!(admin(&tmp, &regenerate).0, 10);
    regenerate["generation"] = json!("0f8fad5b-d9cb-469f-a165-70867728950e");
    assert_eq!(
        admin(&tmp, &regenerate).1["error"],
        "approval_generation_changed"
    );
    assert!(std::fs::read_to_string(path(A)).unwrap() == old);
    regenerate["generation"] = json!(generation);
    let mut unapproved = regenerate.clone();
    unapproved["instanceId"] = json!("48019fb7-882f-4435-8d1d-a3ffb036a415");
    assert_eq!(admin(&tmp, &unapproved).1["error"], "not_approved");
    let mut other_target = regenerate.clone();
    other_target["vaultPath"] = json!(alien);
    assert_eq!(admin(&tmp, &other_target).1["error"], "target_mismatch");
    assert!(std::fs::read_to_string(path(A)).unwrap() == old);
    let (code, reply) = admin(&tmp, &regenerate);
    assert_eq!(code, 0);
    assert_eq!(
        reply,
        json!({"version":1,"requestId":"42","op":"regenerate_token","instanceId":A,"outcome":"ok"})
    );
    let current = std::fs::read_to_string(path(A)).unwrap();
    assert!(current != old);
    assert!(memocampus_native_host::mcp_publication::http_token_text(current.as_bytes()).is_some());
    assert!(std::fs::read_to_string(path(other_id)).unwrap() == other);
    assert_eq!(std::fs::read(tmp.app().join(FILE_NAME)).unwrap(), ledger);
    std::fs::write(path(A), "invalid").unwrap();
    assert_eq!(admin(&tmp, &regenerate).1["error"], "token_file_invalid");
    assert_eq!(std::fs::read_to_string(path(A)).unwrap(), "invalid");
    std::fs::remove_file(path(A)).unwrap();
    assert_eq!(admin(&tmp, &regenerate).0, 0);
    assert!(memocampus_native_host::mcp_publication::http_token_text(
        &std::fs::read(path(A)).unwrap()
    )
    .is_some());
}

#[test]
fn bytes_that_are_not_one_utf8_object_are_refused_by_the_process_too() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let good = request("grant", Some(&x)).to_string();
    for input in [
        [good.as_bytes(), &[0xc3]].concat(),
        format!("{good}{good}").into_bytes(),
        format!("{good}garbage").into_bytes(),
        vec![b' '; 128 * 1024 + 1],
        Vec::new(),
    ] {
        let (code, stdout, stderr) = run(&tmp, &["--mcp-admin"], &input, |_| {});
        let reply: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!((code, reply["outcome"].as_str()), (10, Some("invalid")));
        assert!(stderr.is_empty());
        assert!(!tmp.app().join(FILE_NAME).exists(), "nothing approved");
    }
}

#[test]
fn a_command_line_that_names_the_mode_wrongly_does_nothing_at_all() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let input = request("grant", Some(&x)).to_string();
    for args in [
        &["--mcp-admin", "extra"][..],
        &[
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/",
            "--mcp-admin",
        ][..],
        &["--MCP-ADMIN"][..],
        &["--mcp-admin=1"][..],
    ] {
        let (code, stdout, stderr) = run(&tmp, args, input.as_bytes(), |_| {});
        assert_eq!(code, 2, "{args:?}");
        assert!(stdout.is_empty() && stderr.is_empty(), "{args:?}");
    }
    assert!(!tmp.app().join(FILE_NAME).exists());
}

#[test]
fn the_development_database_override_never_replaces_the_named_vault() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let (x, other) = (vault(&tmp, "x.sqlite3"), vault(&tmp, "other.sqlite3"));
    let (code, granted) = admin_with(&tmp, &request("grant", Some(&x)), |command| {
        command.env("MEMOCAMPUS_DB", &other);
    });
    assert_eq!(code, 0, "{granted}");
    let id = InstanceId::parse(A).unwrap();
    assert!(admit(&tmp.app(), &id, &x).is_ok());
    assert!(admit(&tmp.app(), &id, &other).is_err());
}

#[test]
fn native_messaging_is_unchanged_and_reaches_no_administration() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let app = tmp.app();
    let path = x.to_string_lossy().into_owned();
    // As Chrome starts it (its origin as the argument): the framed protocol as before, and no
    // message of it administers anything, however it is spelled.
    let attempts = [
        json!({ "type": "host_capabilities", "requestId": "c" }),
        json!({ "type": "mcp_admin", "requestId": "1", "op": "grant", "instanceId": A, "vaultPath": path }),
        json!({ "type": "grant", "requestId": "2", "instanceId": A, "vaultPath": path }),
        json!({ "type": "mcp_grant", "requestId": "3", "instanceId": A, "vaultPath": path }),
        json!({ "type": "vault_publication_confirm", "requestId": "4" }),
        json!({ "version": 1, "requestId": "5", "op": "grant", "instanceId": A, "vaultPath": path }),
    ];
    let replies = common::exchange_in(
        &app,
        |command| {
            command
                .arg("chrome-extension://abcdefghijklmnopabcdefghijklmnop/")
                .env("LOCALAPPDATA", tmp.0.join("localappdata"));
        },
        &attempts,
    );
    assert_eq!(replies.len(), attempts.len());
    assert_eq!(replies[0]["ok"], true);
    assert!(replies[0]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("profile_scope_v1")));
    for reply in &replies[1..] {
        assert_eq!(reply["ok"], false, "{reply}");
    }
    assert_eq!(replies[1]["error"], "unknown_type");
    assert_eq!(replies[4]["error"], "mcp_target_pending");
    assert!(!app.join(FILE_NAME).exists(), "nothing approved");
    // A request of the administration protocol framed as Native Messaging, without the flag: not
    // a request of either (no profile scope), and nothing is done.
    let mut command = Command::new(HOST);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    isolated(&mut command, &tmp);
    let mut child = command.spawn().unwrap();
    let body = request("grant", Some(&x)).to_string();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
    stdin.write_all(body.as_bytes()).unwrap();
    drop(stdin);
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    child.wait().unwrap();
    let reply: Value = serde_json::from_slice(&stdout[4..]).unwrap();
    assert_eq!(reply["error"], "profile_scope_required");
    assert!(!app.join(FILE_NAME).exists());
    // Raw administration JSON on a Native Messaging launch is not a frame it accepts either.
    let (code, stdout, _) = run(&tmp, &[], body.as_bytes(), |_| {});
    assert_ne!(code, 0, "an oversized length prefix ends the host");
    assert!(stdout.is_empty());
    assert!(!app.join(FILE_NAME).exists());
}
