//! Issue #105, Slice 1, through the real host binary: one host, a separate active vault and a
//! separate start of recording per Chrome profile, named by the `profileScope` of each request.
//! Temporary app directories and synthetic vaults only; no Chrome, no user data.

mod common;

use common::{OTHER_SCOPE, SCOPE};
use memocampus_native_host::policy_store::PolicyStore;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-scope-{}", uuid::Uuid::new_v4()));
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

/// One host process for `scope`, as the extension of that profile talks to it.
fn host(tmp: &TempDir, scope: &str, messages: &[Value]) -> Vec<Value> {
    let workdir = tmp.0.clone();
    common::exchange_scoped(
        &tmp.app(),
        scope,
        |command| {
            command.current_dir(&workdir);
        },
        messages,
    )
}

fn one(tmp: &TempDir, scope: &str, message: Value) -> Value {
    host(tmp, scope, &[message]).remove(0)
}

/// One host process fed `bodies` exactly as given (no wrapping), with every answer.
fn raw(tmp: &TempDir, bodies: &[Vec<u8>]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_memocampus-native-host"))
        .env("MEMOCAMPUS_APP_DIR", tmp.app())
        .env_remove("MEMOCAMPUS_DB")
        .current_dir(&tmp.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for body in bodies {
        stdin.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
        stdin.write_all(body).unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty(), "host must not log");
    let (mut stdout, mut replies, mut length) = (output.stdout.as_slice(), Vec::new(), [0u8; 4]);
    while stdout.read_exact(&mut length).is_ok() {
        let mut body = vec![0u8; u32::from_ne_bytes(length) as usize];
        stdout.read_exact(&mut body).unwrap();
        replies.push(serde_json::from_slice(&body).unwrap());
    }
    replies
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

/// A shared policy, initialized once for the Windows user.
fn init_policy(tmp: &TempDir) {
    PolicyStore::new(tmp.app()).unwrap().initialize().unwrap();
}

fn create_vault(tmp: &TempDir, scope: &str, path: &Path) -> Value {
    let created = one(
        tmp,
        scope,
        json!({ "type": "vault_create", "requestId": "c", "path": path }),
    );
    assert_eq!(created["ok"], true, "{created}");
    created
}

fn visit(id: &str, url: &str) -> Value {
    json!({ "type": "visit", "id": id, "url": url, "title": "T", "incognito": false,
            "visitedAt": "2026-11-20T10:00:00.000Z", "recordingOccurredAt": "2026-11-20T10:00:00.000Z" })
}

fn visit_ids(path: &Path) -> Vec<String> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut statement = db
        .prepare("SELECT event_id FROM visits ORDER BY 1")
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            found.push(
                path.strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            if path.is_dir() {
                found.extend(
                    files_under(&path)
                        .into_iter()
                        .map(|inner| format!("{}\\{inner}", entry.file_name().to_string_lossy())),
                );
            }
        }
    }
    found.sort();
    found
}

// --- 1. The scope: missing, malformed, another one on a lasting port ---------------------------

#[test]
fn a_request_without_a_valid_profile_scope_is_refused_before_anything_is_read_or_made() {
    let tmp = TempDir::new();
    let status = json!({ "type": "vault_status", "requestId": "s" });
    let event = visit("e1", "https://a.test/");
    let wrapped = |scope: Value| json!({ "type": "scoped_request", "profileScope": scope, "request": status });
    let replies = raw(
        &tmp,
        &[
            // Not wrapped: a request of an earlier extension.
            body(&status),
            body(&event),
            body(&json!({ "type": "policy_status", "requestId": "p" })),
            // Wrapped, with no usable scope.
            body(&json!({ "type": "scoped_request", "request": status })),
            body(&wrapped(Value::Null)),
            body(&wrapped(json!(7))),
            body(&wrapped(json!(SCOPE.to_uppercase()))),
            body(&wrapped(json!(format!("../{SCOPE}")))),
            body(&wrapped(json!(format!("{SCOPE}\\..")))),
            body(&wrapped(json!("..\\..\\Windows"))),
            body(&wrapped(json!("00000000-0000-0000-0000-000000000000"))),
            body(&wrapped(json!("3f2504e0-4f89-11d3-9a0c-0305e82c3301"))),
            // Wrapped, but not one request inside.
            body(&json!({ "type": "scoped_request", "profileScope": SCOPE })),
            body(&json!({ "type": "scoped_request", "profileScope": SCOPE, "request": "x" })),
            body(
                &json!({ "type": "scoped_request", "profileScope": SCOPE, "request": { "type": "scoped_request" } }),
            ),
            body(
                &json!({ "type": "scoped_request", "profileScope": SCOPE, "request": status, "extra": 1 }),
            ),
        ],
    );
    let refusal = |request: Option<&str>, event: Option<&str>, code: &str| json!({ "ok": false, "type": "profile_scope_result", "requestId": request, "eventId": event, "error": code });
    assert_eq!(
        replies,
        [
            refusal(Some("s"), None, "profile_scope_required"),
            refusal(None, Some("e1"), "profile_scope_required"),
            refusal(Some("p"), None, "profile_scope_required"),
            refusal(Some("s"), None, "profile_scope_required"),
            refusal(Some("s"), None, "profile_scope_required"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(Some("s"), None, "profile_scope_invalid"),
            refusal(None, None, "invalid_message"),
            refusal(None, None, "invalid_message"),
            refusal(None, None, "invalid_message"),
            refusal(Some("s"), None, "invalid_message"),
        ]
    );
    assert!(
        !tmp.app().exists(),
        "no directory, config or vault may appear"
    );
}

#[test]
fn the_capability_question_needs_no_scope_and_names_profile_scope_v1() {
    let tmp = TempDir::new();
    let replies = raw(
        &tmp,
        &[body(
            &json!({ "type": "host_capabilities", "requestId": "h" }),
        )],
    );
    assert_eq!(replies[0]["ok"], true);
    assert!(replies[0]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("profile_scope_v1")));
    assert!(!tmp.app().exists());
}

#[test]
fn a_lasting_port_serves_the_first_profile_it_names_and_no_other() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let a = tmp.0.join("a.sqlite3");
    create_vault(&tmp, SCOPE, &a);
    let status = json!({ "type": "vault_status", "requestId": "s" });
    let replies = raw(
        &tmp,
        &[
            body(&common::wrap(SCOPE, &status)),
            body(&common::wrap(OTHER_SCOPE, &status)),
            body(&common::wrap(SCOPE, &status)),
        ],
    );
    assert_eq!(replies[0]["status"]["state"], "ready");
    assert_eq!(
        replies[1],
        json!({ "ok": false, "type": "profile_scope_result", "requestId": "s", "eventId": null, "error": "profile_scope_mismatch" })
    );
    assert_eq!(
        replies[2]["status"]["state"], "ready",
        "the first profile is still served"
    );
    assert!(!common::profile_dir_of(&tmp.app(), OTHER_SCOPE).exists());
}

// --- 2. Two profiles: separate vaults, events, searches and management ------------------------

#[test]
fn two_profiles_have_their_own_vault_and_never_see_or_store_into_each_other() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    common::start_recording_in(&tmp.app(), SCOPE);
    common::start_recording_in(&tmp.app(), OTHER_SCOPE);
    let (a, b) = (tmp.0.join("a.sqlite3"), tmp.0.join("b.sqlite3"));
    let created_a = create_vault(&tmp, SCOPE, &a);
    let created_b = create_vault(&tmp, OTHER_SCOPE, &b);
    assert_ne!(
        created_a["status"]["vaultToken"], created_b["status"]["vaultToken"],
        "two vaults"
    );
    assert_eq!(
        one(&tmp, SCOPE, visit("from-a", "https://a.test/"))["ok"],
        true
    );
    assert_eq!(
        one(&tmp, OTHER_SCOPE, visit("from-b", "https://b.test/"))["ok"],
        true
    );
    assert_eq!(visit_ids(&a), ["from-a"]);
    assert_eq!(visit_ids(&b), ["from-b"]);
    // Searches and status name each profile's own vault.
    let search = json!({ "type": "search_pages", "requestId": "q" });
    let found_a = one(&tmp, SCOPE, search.clone());
    let found_b = one(&tmp, OTHER_SCOPE, search);
    assert_eq!(found_a["items"].as_array().unwrap().len(), 1);
    assert_eq!(found_a["items"][0]["url"], "https://a.test/");
    assert_eq!(found_b["items"][0]["url"], "https://b.test/");
    assert_eq!(found_a["vaultToken"], created_a["status"]["vaultToken"]);
    assert_eq!(found_b["vaultToken"], created_b["status"]["vaultToken"]);
    // A management request of A, made with A's vault token, cannot reach B's vault.
    let backups = tmp.0.join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    let crossed = one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_backup", "requestId": "b", "directory": backups, "expectedVaultToken": created_a["status"]["vaultToken"] }),
    );
    assert_eq!(crossed["ok"], false, "{crossed}");
    assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 0);
    // A visit of A that names A's selection is refused by B's host process, as B's selection.
    let mut stamped = common::stamp(&tmp.app(), SCOPE, &visit("crossed", "https://a.test/x"));
    stamped = common::wrap(OTHER_SCOPE, &stamped);
    let replies = raw(&tmp, &[body(&stamped)]);
    assert_eq!(
        replies[0]["error"], "vault_selection_changed",
        "{}",
        replies[0]
    );
    assert_eq!(visit_ids(&a), ["from-a"]);
    assert_eq!(visit_ids(&b), ["from-b"]);
}

#[test]
fn a_new_profile_starts_with_no_vault_and_its_default_vault_is_in_its_own_directory() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let a = tmp.0.join("a.sqlite3");
    create_vault(&tmp, SCOPE, &a);
    let shown = one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_status", "requestId": "s" }),
    );
    assert_eq!(shown["status"]["state"], "not_configured");
    let other = common::profile_dir_of(&tmp.app(), OTHER_SCOPE);
    assert!(
        shown["status"]["defaultPath"]
            .as_str()
            .unwrap()
            .ends_with(&format!("profiles\\{OTHER_SCOPE}\\memocampus.sqlite3")),
        "{shown}"
    );
    assert_eq!(shown["status"]["defaultExists"], false);
    assert!(!other.exists(), "showing the status makes nothing");
    let created = one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_create", "requestId": "c", "useDefault": true }),
    );
    assert_eq!(created["ok"], true, "{created}");
    assert!(other.join("memocampus.sqlite3").exists());
    assert!(!common::profile_dir(&tmp.app())
        .join("memocampus.sqlite3")
        .exists());
}

// --- 3. One vault, one profile ---------------------------------------------------------------

#[test]
fn a_vault_active_in_one_profile_cannot_be_selected_by_another_however_it_is_named() {
    let tmp = TempDir::new();
    let a = tmp.0.join("a.sqlite3");
    create_vault(&tmp, SCOPE, &a);
    let config_a = std::fs::read(common::profile_dir(&tmp.app()).join("config.json")).unwrap();
    let upper = PathBuf::from(a.to_string_lossy().to_uppercase());
    let link = tmp.0.join("hard-link.sqlite3");
    std::fs::hard_link(&a, &link).unwrap();
    for path in [&a, &upper, &link] {
        let refused = one(
            &tmp,
            OTHER_SCOPE,
            json!({ "type": "vault_open", "requestId": "o", "path": path }),
        );
        assert_eq!(
            refused["error"], "vault_in_use_by_other_profile",
            "{path:?}: {refused}"
        );
    }
    assert!(!common::profile_dir_of(&tmp.app(), OTHER_SCOPE)
        .join("config.json")
        .exists());
    assert_eq!(
        std::fs::read(common::profile_dir(&tmp.app()).join("config.json")).unwrap(),
        config_a,
        "the owner's selection is untouched"
    );
    // A vault file the owner names but that is gone is not free either: creating a new one at
    // that path would make both profiles open it.
    std::fs::remove_file(&link).unwrap();
    std::fs::remove_file(&a).unwrap();
    let refused = one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_create", "requestId": "c", "path": a }),
    );
    assert_eq!(
        refused["error"], "vault_in_use_by_other_profile",
        "{refused}"
    );
    // The profile itself may select it again, and another profile may take another vault.
    create_vault(&tmp, OTHER_SCOPE, &tmp.0.join("b.sqlite3"));
}

#[test]
fn two_profiles_selecting_one_vault_at_once_bind_it_to_exactly_one() {
    for _ in 0..3 {
        let tmp = TempDir::new();
        let shared = tmp.0.join("shared.sqlite3");
        // Made as a vault by a third profile, which then moves on to its own.
        let third = "11111111-2222-4333-8444-555555555555";
        create_vault(&tmp, third, &shared);
        create_vault(&tmp, third, &tmp.0.join("third-own.sqlite3"));
        let replies: Vec<Value> = std::thread::scope(|scope| {
            let runs: Vec<_> = [SCOPE, OTHER_SCOPE]
                .into_iter()
                .map(|profile| {
                    let (tmp, shared) = (&tmp, &shared);
                    scope.spawn(move || {
                        one(
                            tmp,
                            profile,
                            json!({ "type": "vault_open", "requestId": "o", "path": shared }),
                        )
                    })
                })
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        let won = replies.iter().filter(|reply| reply["ok"] == true).count();
        assert_eq!(won, 1, "{replies:?}");
        let lost = replies.iter().find(|reply| reply["ok"] != true).unwrap();
        assert!(
            ["vault_in_use_by_other_profile", "vault_busy"]
                .contains(&lost["error"].as_str().unwrap()),
            "{lost}"
        );
        let bound: Vec<_> = [SCOPE, OTHER_SCOPE]
            .into_iter()
            .filter(|profile| {
                common::profile_dir_of(&tmp.app(), profile)
                    .join("config.json")
                    .exists()
            })
            .collect();
        assert_eq!(bound.len(), 1, "{bound:?}");
    }
}

// --- 4. Starting to record is the profile's own ----------------------------------------------

#[test]
fn a_profile_never_inherits_the_start_of_recording_of_another() {
    let tmp = TempDir::new();
    let (a, b) = (tmp.0.join("a.sqlite3"), tmp.0.join("b.sqlite3"));
    create_vault(&tmp, SCOPE, &a);
    let draft: Value = serde_json::from_str(memocampus_native_host::policy::DEFAULT_JSON).unwrap();
    let started = one(
        &tmp,
        SCOPE,
        json!({ "type": "policy_start", "requestId": "p", "policy": draft }),
    );
    assert_eq!(started["ok"], true, "{started}");
    let status = json!({ "type": "policy_status", "requestId": "s" });
    let shown_a = one(&tmp, SCOPE, status.clone());
    assert_eq!(shown_a["state"], "ready");
    assert_eq!(shown_a["profileRecording"], "started");
    assert_eq!(shown_a["vaultSelected"], true);
    // B: the policy is there, but B never started; no vault yet either.
    let shown_b = one(&tmp, OTHER_SCOPE, status.clone());
    assert_eq!(shown_b["state"], "ready");
    assert_eq!(shown_b["profileRecording"], "not_started");
    assert_eq!(shown_b["vaultSelected"], false);
    let batch = json!({ "type": "policy_evaluate_batch", "requestId": "e", "purpose": "record",
                        "items": [{ "id": "1", "url": "https://b.test/" }] });
    assert_eq!(
        one(&tmp, OTHER_SCOPE, batch.clone())["error"],
        "recording_not_started"
    );
    // Without the purpose (judging what is kept), B is answered and named no selection.
    let mut plain = batch.clone();
    plain.as_object_mut().unwrap().remove("purpose");
    let judged = one(&tmp, OTHER_SCOPE, plain);
    assert_eq!(judged["ok"], true, "{judged}");
    assert!(judged.get("selectionGeneration").is_none());
    // Starting B needs B's own usable vault.
    let start_b = json!({ "type": "profile_recording_start", "requestId": "r" });
    assert_eq!(
        one(&tmp, OTHER_SCOPE, start_b.clone())["error"],
        "vault_not_configured"
    );
    create_vault(&tmp, OTHER_SCOPE, &b);
    assert_eq!(
        one(&tmp, OTHER_SCOPE, batch.clone())["error"],
        "recording_not_started"
    );
    let refused = one(&tmp, OTHER_SCOPE, visit("before-start", "https://b.test/"));
    assert_eq!(refused["error"], "recording_not_started", "{refused}");
    assert!(visit_ids(&b).is_empty());
    let started_b = one(&tmp, OTHER_SCOPE, start_b.clone());
    assert_eq!(started_b["ok"], true, "{started_b}");
    let at = started_b["startedAt"].as_u64().unwrap();
    assert_eq!(
        one(&tmp, OTHER_SCOPE, start_b)["startedAt"],
        at,
        "a start is kept"
    );
    // Now B records, into its own selection only, and nothing that happened before its start.
    let judged = one(&tmp, OTHER_SCOPE, batch);
    assert_eq!(judged["items"][0]["decision"], "allow");
    let selection = judged["selectionGeneration"].as_str().unwrap().to_owned();
    let config_b: Value = serde_json::from_slice(
        &std::fs::read(common::profile_dir_of(&tmp.app(), OTHER_SCOPE).join("config.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(config_b["selectionGeneration"], selection.as_str());
    let before = json!({ "type": "visit", "id": "late", "url": "https://b.test/late", "title": "T", "incognito": false,
                         "visitedAt": "2099-01-01T00:00:00.000Z", "recordingOccurredAt": "2026-01-01T00:00:00.000Z" });
    assert_eq!(one(&tmp, OTHER_SCOPE, before)["dropped"], "policy");
    let after = chrono_after(at);
    let mut later = visit("after-start", "https://b.test/");
    later["recordingOccurredAt"] = after.into();
    assert_eq!(one(&tmp, OTHER_SCOPE, later)["ok"], true);
    assert_eq!(visit_ids(&b), ["after-start"]);
    assert!(visit_ids(&a).is_empty());
}

/// An ISO 8601 instant one second after `ms` (milliseconds since 1970), as the extension writes it.
fn chrono_after(ms: u64) -> String {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms + 1000);
    let seconds = at.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

// --- 5. An event goes only to the selection it was accepted for -------------------------------

#[test]
fn an_event_is_stored_only_in_the_selection_it_was_accepted_for() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    common::start_recording(&tmp.app());
    let (a, b) = (tmp.0.join("a.sqlite3"), tmp.0.join("b.sqlite3"));
    create_vault(&tmp, SCOPE, &a);
    // Accepted while A was selected.
    let accepted = common::stamp(&tmp.app(), SCOPE, &visit("queued", "https://a.test/"));
    // An event of an earlier version names no selection at all.
    let mut unbound = visit("unbound", "https://a.test/old");
    unbound["selectionGeneration"] = Value::Null;
    let refused = one(&tmp, SCOPE, unbound);
    assert_eq!(refused["error"], "vault_selection_required", "{refused}");
    // The user switches to B, then back to A: neither B nor the new selection of A takes it.
    create_vault(&tmp, SCOPE, &b);
    assert_eq!(
        one(&tmp, SCOPE, accepted.clone())["error"],
        "vault_selection_changed"
    );
    let back = one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_open", "requestId": "o", "path": a }),
    );
    assert_eq!(back["ok"], true, "{back}");
    assert_eq!(
        one(&tmp, SCOPE, accepted)["error"],
        "vault_selection_changed"
    );
    assert!(visit_ids(&a).is_empty());
    assert!(visit_ids(&b).is_empty());
    // An event accepted now goes in.
    assert_eq!(
        one(&tmp, SCOPE, visit("now", "https://a.test/"))["ok"],
        true
    );
    assert_eq!(visit_ids(&a), ["now"]);
}

// --- 6. The shared policy applies to every profile ----------------------------------------------

#[test]
fn the_shared_policy_refuses_the_same_urls_in_every_profile() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let store = PolicyStore::new(tmp.app()).unwrap();
    let current = store.load().unwrap();
    let mut next = current.policy.clone();
    next.layers.never_save.rules.push("never.test".into());
    store.update(&current, next).unwrap();
    for (scope, vault) in [(SCOPE, "a.sqlite3"), (OTHER_SCOPE, "b.sqlite3")] {
        common::start_recording_in(&tmp.app(), scope);
        let path = tmp.0.join(vault);
        create_vault(&tmp, scope, &path);
        let batch = one(
            &tmp,
            scope,
            json!({ "type": "policy_evaluate_batch", "requestId": "e", "purpose": "record",
                    "items": [{ "id": "1", "url": "https://never.test/" }, { "id": "2", "url": "https://ok.test/" }] }),
        );
        assert_eq!(batch["items"][0]["decision"], "never_save", "{scope}");
        assert_eq!(batch["items"][1]["decision"], "allow", "{scope}");
        assert_eq!(
            one(&tmp, scope, visit("n", "https://never.test/"))["dropped"],
            "policy"
        );
        assert!(visit_ids(&path).is_empty(), "{scope}");
    }
}

// --- 7. The config of v0.1.0 is never followed; only its MCP publication is withdrawn -------------

/// Issue #105: the config of v0.1.0 binds no profile and is never selected or migrated. Slice 2A: its
/// MCP publication alone is set back to pending (at the host's start), so an MCP server of v0.1.0
/// still running reads nothing more; its vault, mode, location and token stay as they were.
#[test]
fn the_config_of_v0_1_0_is_never_followed_and_only_its_publication_is_withdrawn() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    std::fs::create_dir_all(tmp.app()).unwrap();
    // v0.1.0: the active vault in the app directory's own config, published.
    let legacy = tmp.app().join("memocampus.sqlite3");
    Connection::open(&legacy)
        .unwrap()
        .execute_batch(&memocampus_native_host::schema::create_sql())
        .unwrap();
    let config = json!({ "version": 2, "activeVault": legacy, "mode": "plain",
        "publication": { "vaultToken": memocampus_native_host::active_vault::vault_token(&legacy).unwrap(), "state": "confirmed" } });
    std::fs::write(tmp.app().join("config.json"), config.to_string()).unwrap();
    let (config_before, vault_before) = (
        std::fs::read(tmp.app().join("config.json")).unwrap(),
        std::fs::read(&legacy).unwrap(),
    );
    let mut files_before = files_under(&tmp.app());
    let replies = host(
        &tmp,
        SCOPE,
        &[
            json!({ "type": "vault_status", "requestId": "s" }),
            visit("v", "https://a.test/"),
            json!({ "type": "search_pages", "requestId": "q" }),
            json!({ "type": "policy_status", "requestId": "p" }),
        ],
    );
    assert_eq!(replies[0]["status"]["state"], "not_configured");
    assert_eq!(replies[0]["status"]["publication"], Value::Null);
    assert_eq!(replies[1]["ok"], false);
    assert_eq!(replies[2]["error"], "vault_not_configured");
    assert_eq!(replies[3]["vaultSelected"], false);
    // Nothing was made in the app directory but the lock v0.1.0 itself writes under.
    files_before.push("config.lock".into());
    files_before.sort();
    assert_eq!(files_under(&tmp.app()), files_before);
    let mut withdrawn: Value = serde_json::from_slice(&config_before).unwrap();
    withdrawn["publication"]["state"] = "pending".into();
    let now: Value =
        serde_json::from_slice(&std::fs::read(tmp.app().join("config.json")).unwrap()).unwrap();
    assert_eq!(now, withdrawn, "only the publication's state changed");
    let config_before = std::fs::read(tmp.app().join("config.json")).unwrap();
    // The user selects it again by hand: it is a vault like any other, its MCP approval not carried.
    let opened = one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_open", "requestId": "o", "path": legacy }),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    assert_eq!(opened["status"]["publication"], "pending");
    assert_eq!(
        std::fs::read(tmp.app().join("config.json")).unwrap(),
        config_before
    );
    assert_eq!(std::fs::read(&legacy).unwrap(), vault_before);
}
