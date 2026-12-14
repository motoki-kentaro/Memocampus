//! Issue #105, Slice 2C-5: the administration mode, in process. Temporary application directories
//! and synthetic vaults only (`vault::tests::TempDir`); nothing of the user's is read or written.

use super::*;
use crate::vault::tests::TempDir;
use memocampus_native_host::mcp_publication::{admit, GateError, FILE_NAME};
use memocampus_native_host::policy_store::PolicyStore;
use serde_json::{json, Value};
use std::fs;

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
const SCOPE: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";

/// A test never opens a file dialog.
struct NoDialogs;

impl crate::dialog::Dialogs for NoDialogs {
    fn choose_new_vault(&self, _: &Path, _: &str) -> Option<PathBuf> {
        None
    }
    fn choose_existing_vault(&self, _: Option<&Path>) -> Option<PathBuf> {
        None
    }
    fn choose_backup_dir(&self) -> Option<PathBuf> {
        None
    }
    fn choose_export_file(&self, _: &str, _: &str) -> Option<PathBuf> {
        None
    }
    fn choose_convert_target(&self, _: &Path, _: &str, _: bool) -> Option<PathBuf> {
        None
    }
}

fn id(text: &str) -> InstanceId {
    InstanceId::parse(text).unwrap()
}

/// The environment of the administration mode over a temporary application directory.
fn env(tmp: &TempDir) -> Environment {
    Environment {
        profile_dir: None,
        db_override: None,
        ..tmp.env()
    }
}

fn app(tmp: &TempDir) -> PathBuf {
    tmp.env().app_dir.unwrap()
}

fn init_policy(tmp: &TempDir) {
    PolicyStore::new(app(tmp)).unwrap().initialize().unwrap();
}

fn vault(tmp: &TempDir, name: &str) -> PathBuf {
    let path = tmp.0.join(name);
    crate::vault::create_vault(&path).unwrap();
    path
}

fn send(env: &Environment, request: &Value) -> Value {
    send_bytes(env, request.to_string().as_bytes())
}

fn send_bytes(env: &Environment, bytes: &[u8]) -> Value {
    let response = respond(env, &mut &bytes[..]);
    let encoded = response.to_bytes();
    assert!(encoded.len() <= MAX_RESPONSE_BYTES);
    let value: Value = serde_json::from_slice(&encoded).unwrap();
    // The exit code always says the outcome.
    let expected = match value["outcome"].as_str().unwrap() {
        "ok" => EXIT_OK,
        "invalid" => EXIT_INVALID,
        "rejected" => EXIT_REJECTED,
        "failed" => EXIT_FAILED,
        "partial" => EXIT_PARTIAL,
        other => panic!("{other}"),
    };
    assert_eq!(response.exit_code(), expected, "{value}");
    value
}

fn request(op: &str, instance: &str, vault: Option<&Path>) -> Value {
    let mut request = json!({ "version": 1, "requestId": "r-1", "op": op, "instanceId": instance });
    if let Some(vault) = vault {
        request["vaultPath"] = vault.to_string_lossy().into_owned().into();
    }
    request
}

fn ledger(tmp: &TempDir) -> Option<Vec<u8>> {
    fs::read(app(tmp).join(FILE_NAME)).ok()
}

fn token_file(tmp: &TempDir, instance: &str) -> PathBuf {
    id(instance).token_path(&app(tmp))
}

fn issue_token(tmp: &TempDir, instance: &str) -> PathBuf {
    let token = token_file(tmp, instance);
    fs::create_dir_all(token.parent().unwrap()).unwrap();
    fs::write(&token, "secret-http-token").unwrap();
    token
}

// --- Invocation ----------------------------------------------------------------------------------

#[test]
fn only_the_lone_flag_is_the_administration_mode_and_chrome_launches_are_untouched() {
    let call = |args: &[&str]| invocation(args.iter().map(OsString::from));
    // Chrome's launches (and a launch with no argument) stay the Native Messaging host.
    for args in [
        &[][..],
        &["chrome-extension://abcdefghijklmnopabcdefghijklmnop/"][..],
        &[
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/",
            "--parent-window=0",
        ][..],
        &["--something-else"][..],
    ] {
        assert_eq!(call(args), Invocation::NativeMessaging, "{args:?}");
    }
    assert_eq!(call(&["--mcp-admin"]), Invocation::Admin);
    // Named in any other way: refused, never taken as either mode.
    for args in [
        &["--mcp-admin", "extra"][..],
        &[
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/",
            "--mcp-admin",
        ][..],
        &["--mcp-admin", "--mcp-admin"][..],
        &["--MCP-ADMIN"][..],
        &["--mcp-admin=1"][..],
        &["-mcp-admin"][..],
        &["/mcp-admin"][..],
        &[" --mcp-admin"][..],
    ] {
        assert_eq!(call(args), Invocation::Refused, "{args:?}");
    }
}

// --- Protocol ------------------------------------------------------------------------------------

#[test]
fn a_request_that_is_not_exactly_valid_is_refused_and_nothing_is_done() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let target = vault(&tmp, "v.sqlite3");
    let env = env(&tmp);
    let good = request("grant", A, Some(&target));
    let with = |change: &dyn Fn(&mut Value)| {
        let mut value = good.clone();
        change(&mut value);
        value.to_string().into_bytes()
    };
    let text = good.to_string();
    let path = serde_json::to_string(&target.to_string_lossy()).unwrap();
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (Vec::new(), "request_malformed"),
        (b"   ".to_vec(), "request_malformed"),
        (b"null".to_vec(), "request_malformed"),
        (b"[]".to_vec(), "request_malformed"),
        (b"{".to_vec(), "request_malformed"),
        // A second value, or anything after the object.
        (format!("{text}{text}").into_bytes(), "request_malformed"),
        (format!("{text}\n{text}").into_bytes(), "request_malformed"),
        (format!("{text} x").into_bytes(), "request_malformed"),
        (format!("{text}\0").into_bytes(), "request_malformed"),
        // Not UTF-8, or UTF-8 with a byte-order mark.
        (
            [text.as_bytes(), &[0xff]].concat(),
            "request_not_utf8",
        ),
        (
            [&[0xef, 0xbb, 0xbf][..], text.as_bytes()].concat(),
            "request_malformed",
        ),
        // A field twice (the derived deserializer refuses it; never "the last one wins").
        (
            format!(
                r#"{{"version":1,"requestId":"r","op":"grant","op":"status","instanceId":"{A}","vaultPath":{path}}}"#
            )
            .into_bytes(),
            "request_malformed",
        ),
        (
            format!(
                r#"{{"version":1,"requestId":"r","op":"grant","instanceId":"{A}","instanceId":"{B}","vaultPath":{path}}}"#
            )
            .into_bytes(),
            "request_malformed",
        ),
        (with(&|v| v["extra"] = true.into()), "request_malformed"),
        (with(&|v| v["vaultToken"] = "x".into()), "request_malformed"),
        (with(&|v| v["version"] = "1".into()), "request_malformed"),
        (with(&|v| v["version"] = json!(1.0)), "request_malformed"),
        (with(&|v| v["version"] = json!(-1)), "request_malformed"),
        (with(&|v| v["version"] = Value::Null), "request_malformed"),
        (with(&|v| v["op"] = json!(["grant"])), "request_malformed"),
        (with(&|v| v["instanceId"] = json!(1)), "request_malformed"),
        (with(&|v| v["vaultPath"] = Value::Null), "request_malformed"),
        (
            with(&|v| {
                v.as_object_mut().unwrap().remove("requestId");
            }),
            "request_malformed",
        ),
        (with(&|v| v["requestId"] = "".into()), "request_id_invalid"),
        (with(&|v| v["requestId"] = "a b".into()), "request_id_invalid"),
        (with(&|v| v["requestId"] = "x".repeat(65).into()), "request_id_invalid"),
        (with(&|v| v["requestId"] = "é".into()), "request_id_invalid"),
        (with(&|v| v["version"] = 2.into()), "version_unsupported"),
        (with(&|v| v["version"] = 0.into()), "version_unsupported"),
        (with(&|v| v["op"] = "Grant".into()), "operation_unknown"),
        (with(&|v| v["op"] = "withdraw_all".into()), "operation_unknown"),
        (with(&|v| v["op"] = "".into()), "operation_unknown"),
        (
            with(&|v| v["instanceId"] = A.to_uppercase().into()),
            "instance_id_invalid",
        ),
        (
            with(&|v| v["instanceId"] = "0f8fad5b-d9cb-169f-a165-70867728950e".into()),
            "instance_id_invalid",
        ),
        (
            with(&|v| v["instanceId"] = format!("{{{A}}}").into()),
            "instance_id_invalid",
        ),
        (with(&|v| v["instanceId"] = "..".into()), "instance_id_invalid"),
        (
            with(&|v| {
                v.as_object_mut().unwrap().remove("vaultPath");
            }),
            "vault_path_required",
        ),
        (with(&|v| v["vaultPath"] = "".into()), "vault_path_invalid"),
        (with(&|v| v["vaultPath"] = "v.sqlite3".into()), "vault_path_invalid"),
        (
            with(&|v| v["vaultPath"] = r"C:v.sqlite3".into()),
            "vault_path_invalid",
        ),
        (
            with(&|v| v["vaultPath"] = "C:\\a\0b".into()),
            "vault_path_invalid",
        ),
        (
            with(&|v| v["vaultPath"] = format!(r"C:\{}", "a".repeat(MAX_PATH_UNITS)).into()),
            "vault_path_invalid",
        ),
        (
            request("revoke", A, Some(&target)).to_string().into_bytes(),
            "vault_path_unexpected",
        ),
        (
            request("forget", A, Some(&target)).to_string().into_bytes(),
            "vault_path_unexpected",
        ),
    ];
    for (bytes, code) in cases {
        let reply = send_bytes(&env, &bytes);
        assert_eq!(reply["outcome"], "invalid", "{reply}");
        assert_eq!(reply["error"], code, "{}", String::from_utf8_lossy(&bytes));
        assert_eq!(reply["version"], 1);
        assert!(reply.get("effects").is_none() && reply.get("approval").is_none());
        assert_eq!(ledger(&tmp), None, "nothing was approved");
    }
    // What was valid is echoed, nothing else.
    let reply = send_bytes(&env, &with(&|v| v["instanceId"] = "x".into()));
    assert_eq!(
        (&reply["requestId"], &reply["op"], &reply["instanceId"]),
        (&json!("r-1"), &json!("grant"), &Value::Null)
    );
    let reply = send_bytes(&env, &with(&|v| v["version"] = 2.into()));
    assert_eq!(
        (&reply["requestId"], &reply["op"], &reply["instanceId"]),
        (&json!("r-1"), &Value::Null, &Value::Null)
    );
    // The same request, valid: done.
    let reply = send(&env, &good);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(ledger(&tmp).is_some());
}

/// Reads endlessly and counts what was taken: an oversized request is never read whole.
struct Endless(usize);

impl Read for Endless {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        buf.fill(b' ');
        self.0 += buf.len();
        Ok(buf.len())
    }
}

#[test]
fn the_request_size_is_bounded_before_anything_is_held_or_parsed() {
    let tmp = TempDir::new();
    let env = env(&tmp);
    // Exactly at the limit (padded with whitespace after the object): accepted.
    let text = request("status", A, Some(&tmp.0.join("v.sqlite3"))).to_string();
    let mut at_limit = text.clone().into_bytes();
    at_limit.resize(MAX_REQUEST_BYTES, b' ');
    assert_eq!(send_bytes(&env, &at_limit)["outcome"], "ok");
    // One byte more: refused.
    let mut over = at_limit.clone();
    over.push(b' ');
    let reply = send_bytes(&env, &over);
    assert_eq!(
        (&reply["outcome"], &reply["error"], &reply["requestId"]),
        (&json!("invalid"), &json!("request_too_large"), &Value::Null)
    );
    // An input that never ends: refused after at most one byte beyond the limit.
    let mut endless = Endless(0);
    let response = respond(&env, &mut endless);
    assert_eq!(response.exit_code(), EXIT_INVALID);
    assert!(endless.0 <= MAX_REQUEST_BYTES + 8 * 1024, "{}", endless.0);
    // A long non-ASCII path the tray's settings accept fits (32 767 UTF-16 units, 3 bytes each).
    let long = format!(r"C:\{}", "あ".repeat(MAX_PATH_UNITS - 3));
    assert_eq!(long.encode_utf16().count(), MAX_PATH_UNITS);
    let bytes = json!({ "version": 1, "requestId": "r", "op": "status", "instanceId": A, "vaultPath": long })
        .to_string();
    assert!(bytes.len() <= MAX_REQUEST_BYTES, "{}", bytes.len());
    assert_eq!(send_bytes(&env, bytes.as_bytes())["outcome"], "ok");
}

// --- status --------------------------------------------------------------------------------------

#[test]
fn status_tells_each_relation_apart_and_creates_nothing() {
    let tmp = TempDir::new();
    let env = env(&tmp);
    let app = app(&tmp);
    // No application directory at all: no approval, and nothing is created by looking.
    let reply = send(&env, &request("status", A, Some(&tmp.0.join("x.sqlite3"))));
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        reply["status"],
        json!({ "approval": "none", "target": "missing" })
    );
    assert!(!app.exists(), "status created nothing");
    init_policy(&tmp);
    let (x, y) = (vault(&tmp, "x.sqlite3"), vault(&tmp, "y.sqlite3"));
    let listing = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing(&app);
    let reply = send(&env, &request("status", A, Some(&x)));
    assert_eq!(
        reply["status"],
        json!({ "approval": "none", "target": "present" })
    );
    assert_eq!(listing(&app), before, "no lock file, no ledger");
    let granted = send(&env, &request("grant", A, Some(&x)));
    let generation = granted["approval"]["generation"].clone();
    let ledger_before = ledger(&tmp);
    // This very file, under another spelling too.
    for path in [x.clone(), PathBuf::from(x.to_string_lossy().to_uppercase())] {
        let reply = send(&env, &request("status", A, Some(&path)));
        assert_eq!(
            reply["status"],
            json!({ "approval": "this_target", "generation": generation, "mode": "plain", "target": "present" }),
            "{}",
            path.display()
        );
    }
    // Another vault.
    let reply = send(&env, &request("status", A, Some(&y)));
    assert_eq!(reply["status"]["approval"], "other_target");
    assert_eq!(reply["status"]["generation"], generation);
    // Another instance: none.
    let reply = send(&env, &request("status", B, Some(&x)));
    assert_eq!(reply["status"]["approval"], "none");
    // Another file at the approved place (replaced): not this approval's vault.
    let aside = tmp.0.join("aside.sqlite3");
    fs::rename(&x, &aside).unwrap();
    let reply = send(&env, &request("status", A, Some(&x)));
    assert_eq!(
        reply["status"],
        json!({ "approval": "target_unverified", "generation": generation, "mode": "plain", "target": "missing" })
    );
    fs::copy(&aside, &x).unwrap();
    let reply = send(&env, &request("status", A, Some(&x)));
    assert_eq!(reply["status"]["approval"], "other_target");
    // The same file moved elsewhere is not the approved place either.
    let reply = send(&env, &request("status", A, Some(&aside)));
    assert_eq!(reply["status"]["approval"], "other_target");
    // A network or device path is never looked at.
    for path in [r"\\unreachable.invalid\share\v.sqlite3", r"\\.\pipe\x"] {
        let reply = send(&env, &request("status", A, Some(Path::new(path))));
        assert_eq!(
            reply["status"],
            json!({ "approval": "target_unverified", "generation": generation, "mode": "plain", "target": "unsupported" }),
            "{path}"
        );
    }
    assert_eq!(ledger(&tmp), ledger_before, "status changed nothing");
    // A damaged ledger: a failure that names it, never "no approval"; the file stays as it is.
    for (text, code) in [
        ("{", "mcp_publications_invalid"),
        (
            "{\"version\":2,\"approvals\":[]}",
            "mcp_publications_invalid",
        ),
    ] {
        fs::write(app.join(FILE_NAME), text).unwrap();
        let reply = send(&env, &request("status", A, Some(&x)));
        assert_eq!(
            (&reply["outcome"], &reply["error"]),
            (&json!("failed"), &json!(code))
        );
        assert!(reply.get("status").is_none());
        assert_eq!(fs::read_to_string(app.join(FILE_NAME)).unwrap(), text);
    }
}

/// Writes `bytes` at `offset` of the existing file `path`, in place (the same file: never a new one
/// at its place), then sets its length to `len` if given. Returns the file's identity before and
/// after, which the caller compares.
fn overwrite_in_place(
    path: &Path,
    offset: u64,
    bytes: &[u8],
    len: Option<u64>,
) -> (String, String) {
    use std::io::{Seek, SeekFrom};
    let before = active_vault::vault_token(path).unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(bytes).unwrap();
    if let Some(len) = len {
        file.set_len(len).unwrap();
    }
    file.sync_all().unwrap();
    drop(file);
    (before, active_vault::vault_token(path).unwrap())
}

/// An encrypted vault, created as the host creates one (in the temporary application directory,
/// with a key protected for the test's own user there).
fn encrypted_vault(tmp: &TempDir, name: &str) -> PathBuf {
    let path = tmp.0.join(name);
    let mut session = crate::vault::Session::new(tmp.env());
    let begun = crate::manage::handle(
        &mut session,
        &NoDialogs,
        &json!({ "type": "vault_create_encrypted", "requestId": "c1", "path": path }),
    );
    assert_eq!(begun["ok"], true, "{begun}");
    let spell = begun["recoverySpell"].as_str().unwrap().to_owned();
    let done = crate::manage::handle(
        &mut session,
        &NoDialogs,
        &json!({ "type": "vault_create_encrypted_commit", "requestId": "c2", "recoverySpell": spell }),
    );
    assert_eq!(done["ok"], true, "{done}");
    path
}

/// Issue #105, Slice 2C-5, Round 1 (S2C5-R1-02): what `status` compares on the file's side is read
/// from the file. The same file (its identity unchanged, checked) rewritten in place to another
/// mode, another salt or junk is not the approved vault any more.
#[test]
fn status_compares_the_identity_read_from_the_file_never_the_approvals_own() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let env = env(&tmp);
    let app = app(&tmp);
    let status = |instance: &str, path: &Path| {
        let reply = send(&env, &request("status", instance, Some(path)));
        assert_eq!(reply["outcome"], "ok", "{reply}");
        (
            reply["status"]["approval"].as_str().unwrap().to_owned(),
            reply["status"]["target"].as_str().unwrap().to_owned(),
        )
    };
    let same_file = |(before, after): (String, String)| {
        assert_eq!(before, after, "rewritten in place: the same file identity");
    };
    let ours = |s: &str| (s.to_owned(), "present".to_owned());

    // 1. A plain vault, approved: this one.
    let plain = vault(&tmp, "plain.sqlite3");
    let granted = send(&env, &request("grant", A, Some(&plain)));
    assert_eq!(granted["approval"]["mode"], "plain", "{granted}");
    assert_eq!(status(A, &plain), ours("this_target"));
    // 3. The same file, its head now a salt (an encrypted vault's, by its whole-page length).
    let head = fs::read(&plain).unwrap()[..16].to_vec();
    let length = fs::metadata(&plain).unwrap().len();
    assert!(cipher::plausible_len(length));
    same_file(overwrite_in_place(&plain, 0, &[0x5a; 16], None));
    assert_eq!(status(A, &plain), ours("other_target"));
    // Its own head again: this one again (nothing but the head decided).
    same_file(overwrite_in_place(&plain, 0, &head, None));
    assert_eq!(status(A, &plain), ours("this_target"));

    // 2. An encrypted vault, approved: this one.
    let secret = encrypted_vault(&tmp, "secret.sqlite3");
    let granted = send(&env, &request("grant", B, Some(&secret)));
    assert_eq!(granted["approval"]["mode"], "encrypted", "{granted}");
    assert_eq!(status(B, &secret), ours("this_target"));
    let salt = fs::read(&secret).unwrap()[..16].to_vec();
    let length = fs::metadata(&secret).unwrap().len();
    // 5. Another salt, the same file and length: another vault id.
    let mut other_salt = salt.clone();
    other_salt[0] ^= 0xff;
    same_file(overwrite_in_place(&secret, 0, &other_salt, None));
    assert_eq!(status(B, &secret), ours("other_target"));
    // 4. The SQLite magic in place of the salt: a plain file now.
    same_file(overwrite_in_place(&secret, 0, cipher::SQLITE_MAGIC, None));
    assert_eq!(status(B, &secret), ours("other_target"));
    // Its own salt again: this one again.
    same_file(overwrite_in_place(&secret, 0, &salt, None));
    assert_eq!(status(B, &secret), ours("this_target"));
    // A salt but a length no encrypted vault has: what it is cannot be told, never this one.
    same_file(overwrite_in_place(&secret, length, &[1; 100], None));
    assert_eq!(status(B, &secret), ours("target_unverified"));
    // 6. Short junk in place: neither a database nor a vault.
    same_file(overwrite_in_place(&secret, 0, b"junk", Some(4)));
    assert_eq!(status(B, &secret), ours("target_unverified"));
    assert_eq!(status(A, &secret), ours("other_target"), "not A's place");

    // 7. Another file put at the approved place atomically: another file identity.
    let aside = tmp.0.join("aside.sqlite3");
    fs::copy(&plain, &aside).unwrap();
    let before = active_vault::vault_token(&plain).unwrap();
    fs::rename(&aside, &plain).unwrap();
    assert_ne!(active_vault::vault_token(&plain).unwrap(), before);
    assert_eq!(status(A, &plain), ours("other_target"));

    // 8. Missing.
    fs::remove_file(&plain).unwrap();
    assert_eq!(
        status(A, &plain),
        ("target_unverified".to_owned(), "missing".to_owned())
    );

    // 9. Unreadable: held open with no sharing by another handle.
    let held = vault(&tmp, "held.sqlite3");
    send(&env, &request("grant", A, Some(&held)));
    assert_eq!(status(A, &held), ours("this_target"));
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _exclusive = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();
        assert_eq!(
            status(A, &held),
            ("target_unverified".to_owned(), "unavailable".to_owned())
        );
    }

    // 12. Status itself changed nothing: not the ledger, not a vault, no file in the application
    // directory.
    let ledger_before = ledger(&tmp);
    let vault_before = fs::read(&held).unwrap();
    let listing = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let app_before = listing(&app);
    for _ in 0..3 {
        status(A, &held);
        status(B, &secret);
    }
    assert_eq!(ledger(&tmp), ledger_before);
    assert_eq!(fs::read(&held).unwrap(), vault_before);
    assert_eq!(listing(&app), app_before);
}

#[test]
fn status_waits_for_no_writer_beyond_its_bound_and_says_busy() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let env = env(&tmp);
    send(&env, &request("grant", A, Some(&x)));
    // A writer holds the lock: status reports it busy (bounded by the reader's 5 s), it never
    // takes the absence of an answer for "not approved".
    let hold = mcp_publication::WriteHold::acquire(&app(&tmp)).unwrap();
    let started = std::time::Instant::now();
    let reply = send(&env, &request("status", A, Some(&x)));
    assert_eq!(
        (&reply["outcome"], &reply["error"]),
        (&json!("failed"), &json!("mcp_publications_busy"))
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    drop(hold);
}

// --- grant ---------------------------------------------------------------------------------------

#[test]
fn grant_records_a_new_generation_each_time_and_keeps_the_credential_only_for_the_same_vault() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let (x, y) = (vault(&tmp, "x.sqlite3"), vault(&tmp, "y.sqlite3"));
    let env = env(&tmp);
    let app = app(&tmp);
    let first = send(&env, &request("grant", A, Some(&x)));
    assert_eq!(first["outcome"], "ok", "{first}");
    assert_eq!(
        (&first["requestId"], &first["op"], &first["instanceId"]),
        (&json!("r-1"), &json!("grant"), &json!(A))
    );
    assert_eq!(first["approval"]["mode"], "plain");
    assert_eq!(first["effects"], json!({ "approval": "recorded" }));
    let generation = first["approval"]["generation"].as_str().unwrap().to_owned();
    assert_eq!(
        admit(&app, &id(A), &x).unwrap().generation.as_str(),
        generation,
        "the generation returned is the one recorded"
    );
    // The same vault again: a new generation, the credential kept (Slice 2A).
    let token = issue_token(&tmp, A);
    let again = send(&env, &request("grant", A, Some(&x)));
    assert_ne!(
        again["approval"]["generation"],
        first["approval"]["generation"]
    );
    assert!(token.exists(), "a direct re-approval keeps the credential");
    // Another vault: the credential is removed before the approval is written.
    let moved = send(&env, &request("grant", A, Some(&y)));
    assert_eq!(moved["outcome"], "ok");
    assert!(!token.exists(), "a credential never reaches another vault");
    assert_eq!(admit(&app, &id(A), &x), Err(GateError::NotApproved));
    assert!(admit(&app, &id(A), &y).is_ok());
    // Other instances are left alone.
    send(&env, &request("grant", B, Some(&x)));
    let b_token = issue_token(&tmp, B);
    send(&env, &request("grant", A, Some(&x)));
    assert!(b_token.exists());
    assert!(admit(&app, &id(B), &x).is_ok());
}

#[test]
fn token_export_observes_approval_instance_and_format_without_writing() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let (x, y) = (vault(&tmp, "x.sqlite3"), vault(&tmp, "y.sqlite3"));
    let env = env(&tmp);
    let export = |id, target: &Path| send(&env, &request("read_token", id, Some(target)));
    assert_eq!(export(A, &x)["error"], "not_approved");
    assert!(!app(&tmp).join(mcp_publication::LOCK_NAME).exists());
    let granted = send(&env, &request("grant", A, Some(&x)));
    assert_eq!(granted["outcome"], "ok");
    let before = ledger(&tmp);
    let file = token_file(&tmp, A);
    assert_eq!(export(A, &x)["error"], "not_issued");
    assert!(!file.exists());
    let material = "b".repeat(64);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &material).unwrap();
    let reply = export(A, &x);
    assert!(reply["token"]["bearerToken"].as_str() == Some(material.as_str()));
    assert_eq!(
        reply["token"]["generation"],
        granted["approval"]["generation"]
    );
    assert_eq!(export(A, &y)["error"], "target_mismatch");
    assert_eq!(export(B, &x)["error"], "not_approved");
    assert!(send(&env, &request("status", A, Some(&x)))
        .get("token")
        .is_none());
    assert!(fs::read_to_string(&file).unwrap() == material);
    assert_eq!(ledger(&tmp), before);
    fs::write(&file, b"invalid").unwrap();
    assert_eq!(export(A, &x)["error"], "token_file_invalid");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(export(A, &x)["error"], "token_io_failed");
}

#[test]
fn grant_refusals_change_nothing_and_say_why() {
    let tmp = TempDir::new();
    let x = vault(&tmp, "x.sqlite3");
    let env = env(&tmp);
    let app = app(&tmp);
    let rejected = |reply: &Value, code: &str| {
        assert_eq!(
            (&reply["outcome"], &reply["error"]),
            (&json!("rejected"), &json!(code)),
            "{reply}"
        );
        assert_eq!(
            reply["effects"],
            json!({ "approval": "unchanged", "credentials": "untouched" })
        );
    };
    // No policy: no basis for what MCP shows.
    rejected(
        &send(&env, &request("grant", A, Some(&x))),
        "policy_unavailable",
    );
    init_policy(&tmp);
    // A missing file, a network path, a work file.
    rejected(
        &send(
            &env,
            &request("grant", A, Some(&tmp.0.join("none.sqlite3"))),
        ),
        "vault_missing",
    );
    rejected(
        &send(
            &env,
            &request("grant", A, Some(Path::new(r"\\server\share\v.sqlite3"))),
        ),
        "location_rejected",
    );
    let partial = tmp.0.join("x.sqlite3.partial");
    fs::copy(&x, &partial).unwrap();
    rejected(
        &send(&env, &request("grant", A, Some(&partial))),
        "vault_work_file",
    );
    // Not a vault at all.
    let text = tmp.0.join("notes.sqlite3");
    fs::write(&text, "not a database, just some text that is long enough").unwrap();
    let reply = send(&env, &request("grant", A, Some(&text)));
    assert_eq!(reply["outcome"], "rejected", "{reply}");
    // The policy is being written (its lock is held): refused at once, never waited for.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(app.join("policy.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let started = std::time::Instant::now();
    rejected(&send(&env, &request("grant", A, Some(&x))), "policy_busy");
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    drop(lock);
    assert_eq!(ledger(&tmp), None, "nothing was ever approved");
    // Then it is.
    assert_eq!(send(&env, &request("grant", A, Some(&x)))["outcome"], "ok");
}

#[test]
fn grant_changes_no_chrome_profile_and_no_vault() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    // A profile with an active vault, as Chrome left it.
    let mut session = crate::vault::Session::new(tmp.profile_env(SCOPE));
    let x = tmp.0.join("x.sqlite3");
    let created = crate::manage::handle(
        &mut session,
        &NoDialogs,
        &json!({ "type": "vault_create", "requestId": "c", "path": x }),
    );
    assert_eq!(created["ok"], true, "{created}");
    let profile_dir = tmp.profile_env(SCOPE).profile_dir.unwrap();
    let config = fs::read(profile_dir.join("config.json")).unwrap();
    let vault_bytes = fs::read(&x).unwrap();
    let env = env(&tmp);
    assert_eq!(send(&env, &request("grant", A, Some(&x)))["outcome"], "ok");
    assert_eq!(send(&env, &request("status", A, Some(&x)))["outcome"], "ok");
    assert_eq!(send(&env, &request("revoke", A, None))["outcome"], "ok");
    assert_eq!(fs::read(profile_dir.join("config.json")).unwrap(), config);
    assert_eq!(
        fs::read(&x).unwrap(),
        vault_bytes,
        "the vault is not written"
    );
    assert!(!app(&tmp).join("config.json").exists());
}

// --- revoke / forget -----------------------------------------------------------------------------

#[test]
fn revoke_and_forget_touch_only_their_instance_and_never_a_vault() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let env = env(&tmp);
    let app = app(&tmp);
    send(&env, &request("grant", A, Some(&x)));
    send(&env, &request("grant", B, Some(&x)));
    let (a_token, b_token) = (issue_token(&tmp, A), issue_token(&tmp, B));
    let reply = send(&env, &request("revoke", A, None));
    assert_eq!(
        (&reply["outcome"], &reply["effects"]),
        (
            &json!("ok"),
            &json!({ "approval": "removed", "credentials": "removed" })
        )
    );
    assert!(!a_token.exists() && b_token.exists());
    assert_eq!(admit(&app, &id(A), &x), Err(GateError::NotApproved));
    assert!(admit(&app, &id(B), &x).is_ok());
    // Again: there is none (the writer's own idempotence), and a residual token goes too.
    issue_token(&tmp, A);
    let again = send(&env, &request("revoke", A, None));
    assert_eq!(
        (&again["outcome"], &again["effects"]),
        (
            &json!("ok"),
            &json!({ "approval": "none", "credentials": "removed" })
        )
    );
    assert!(!a_token.exists());
    // Forget: its approval and its whole directory; the vault and the other instance stay.
    let b_dir = id(B).dir_in(&app);
    fs::write(b_dir.join("notes.txt"), "x").unwrap();
    let reply = send(&env, &request("forget", B, None));
    assert_eq!(
        (&reply["outcome"], &reply["effects"]),
        (
            &json!("ok"),
            &json!({ "approval": "removed", "instanceDir": "removed" })
        )
    );
    assert!(!b_dir.exists());
    assert!(x.exists(), "the vault is never removed");
    assert_eq!(admit(&app, &id(B), &x), Err(GateError::NotApproved));
    // Forgetting what was never there creates nothing.
    let none = send(&env, &request("forget", A, None));
    assert_eq!(none["effects"]["approval"], "none");
    assert!(!id(A).dir_in(&app).exists());
}

#[test]
fn a_partial_revocation_or_forgetting_says_which_half_was_done() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let env = env(&tmp);
    let app = app(&tmp);
    send(&env, &request("grant", A, Some(&x)));
    // The credential cannot be removed (a directory in its place): revoked, credential remains.
    let token = token_file(&tmp, A);
    fs::create_dir_all(&token).unwrap();
    fs::write(token.join("blocker"), "").unwrap();
    let reply = send(&env, &request("revoke", A, None));
    assert_eq!(
        (&reply["outcome"], &reply["error"], &reply["effects"]),
        (
            &json!("partial"),
            &json!("mcp_credentials_remain"),
            &json!({ "approval": "removed", "credentials": "remain" })
        )
    );
    assert_eq!(admit(&app, &id(A), &x), Err(GateError::NotApproved));
    fs::remove_dir_all(&token).unwrap();
    // A damaged ledger: never replaced; the credential removed anyway (the safe half).
    send(&env, &request("grant", A, Some(&x)));
    issue_token(&tmp, A);
    fs::write(app.join(FILE_NAME), "{").unwrap();
    let reply = send(&env, &request("revoke", A, None));
    assert_eq!(
        (&reply["outcome"], &reply["error"], &reply["effects"]),
        (
            &json!("partial"),
            &json!("mcp_publications_invalid"),
            &json!({ "approval": "unchanged", "credentials": "removed" })
        )
    );
    assert!(!token.exists());
    issue_token(&tmp, A);
    let reply = send(&env, &request("forget", A, None));
    assert_eq!(
        (&reply["outcome"], &reply["effects"]),
        (
            &json!("partial"),
            &json!({ "approval": "unchanged", "instanceDir": "removed" })
        )
    );
    assert!(!id(A).dir_in(&app).exists());
    assert_eq!(fs::read_to_string(app.join(FILE_NAME)).unwrap(), "{");
    // The writers' lock cannot be had (another writer holds it): nothing was tried.
    fs::remove_file(app.join(FILE_NAME)).unwrap();
    send(&env, &request("grant", A, Some(&x)));
    let hold = mcp_publication::WriteHold::acquire(&app).unwrap();
    let reply = send(&env, &request("revoke", A, None));
    assert_eq!(
        (&reply["outcome"], &reply["error"], &reply["effects"]),
        (
            &json!("failed"),
            &json!("mcp_publications_busy"),
            &json!({ "approval": "unchanged", "credentials": "unknown" })
        )
    );
    drop(hold);
    assert!(admit(&app, &id(A), &x).is_ok(), "not revoked");
}

#[test]
fn a_grant_whose_writer_fails_says_the_approval_is_unchanged_and_the_credentials_unknown() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let (x, y) = (vault(&tmp, "x.sqlite3"), vault(&tmp, "y.sqlite3"));
    let env = env(&tmp);
    let app = app(&tmp);
    send(&env, &request("grant", A, Some(&x)));
    let before = ledger(&tmp);
    // The token cannot be removed: nothing approved, the old approval stays.
    let token = token_file(&tmp, A);
    fs::create_dir_all(&token).unwrap();
    fs::write(token.join("blocker"), "").unwrap();
    let reply = send(&env, &request("grant", A, Some(&y)));
    assert_eq!(
        (&reply["outcome"], &reply["error"], &reply["effects"]),
        (
            &json!("failed"),
            &json!("mcp_publications_unavailable"),
            &json!({ "approval": "unchanged", "credentials": "unknown" })
        )
    );
    assert!(reply.get("approval").is_none());
    assert_eq!(ledger(&tmp), before);
    assert_eq!(admit(&app, &id(A), &y), Err(GateError::NotApproved));
}

// --- What a response never holds -----------------------------------------------------------------

#[test]
fn no_response_holds_a_token_a_path_or_anything_but_codes_and_ids() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let x = vault(&tmp, "x.sqlite3");
    let env = env(&tmp);
    let http_token = issue_token(&tmp, A);
    let mut replies = Vec::new();
    for op in ["grant", "status", "revoke", "grant", "forget"] {
        let vault = matches!(op, "grant" | "status").then_some(x.as_path());
        replies.push(send(&env, &request(op, A, vault)));
    }
    replies.push(send(
        &env,
        &request("status", A, Some(&tmp.0.join("gone.sqlite3"))),
    ));
    replies.push(send_bytes(&env, b"{"));
    let secrets = [
        memocampus_native_host::active_vault::vault_token(&x).unwrap(),
        "secret-http-token".to_owned(),
        // As JSON writes them (backslashes doubled) and as they are.
        serde_json::to_string(&x.to_string_lossy()).unwrap(),
        x.to_string_lossy().into_owned(),
        "x.sqlite3".to_owned(),
    ];
    for reply in &replies {
        let text = reply.to_string();
        for secret in &secrets {
            assert!(!text.contains(secret.as_str()), "{text}");
        }
        for key in ["vaultToken", "token", "vaultPath", "vaultId", "path"] {
            assert!(!text.contains(&format!("\"{key}\"")), "{text}");
        }
    }
    drop(http_token);
}
