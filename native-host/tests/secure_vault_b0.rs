//! Issue #51, Slice B0, through the real host binary: publication decisions over Native Messaging,
//! and many host processes switching the active vault at once (B0-5). Temp directories as
//! `MEMOCAMPUS_APP_DIR` only.
//!
//! Issue #105: the host serves one Chrome profile per process (`common`), with its config in the
//! profile's own directory. The version 1 → 2 migration at start (PO decision P3) is gone with it:
//! the app directory's config.json of earlier versions is never read, migrated or rewritten.

use memocampus_native_host::active_vault::{self, Config, PublicationState};
use memocampus_native_host::policy_store::PolicyStore;
use memocampus_native_host::schema;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

mod common;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-b0-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("app")).unwrap();
        Self(dir)
    }

    fn app(&self) -> PathBuf {
        self.0.join("app")
    }

    fn vault(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        Connection::open(&path)
            .unwrap()
            .execute_batch(&schema::create_sql())
            .unwrap();
        path
    }

    /// The test profile's directory: its config.json lives there (Issue #105).
    fn profile(&self) -> PathBuf {
        common::profile_dir(&self.app())
    }

    fn config(&self) -> Config {
        active_vault::read_config(&self.profile()).unwrap().unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn host(tmp: &TempDir, messages: &[Value]) -> Vec<Value> {
    host_in(&tmp.0, messages)
}

/// One host process with `<dir>/app` as its application directory, for the test profile.
fn host_in(dir: &Path, messages: &[Value]) -> Vec<Value> {
    let workdir = dir.to_owned();
    common::exchange_in(
        &dir.join("app"),
        |command| {
            command.current_dir(&workdir);
        },
        messages,
    )
}

fn status(tmp: &TempDir) -> Value {
    host(tmp, &[json!({ "type": "vault_status", "requestId": "s" })])[0]["status"].clone()
}

fn legacy(tmp: &TempDir, vault: &Path) {
    std::fs::write(
        tmp.app().join("config.json"),
        json!({"version": 1, "activeVault": vault, "locationApproved": false}).to_string(),
    )
    .unwrap();
}

/// Issue #105: the config.json of v0.1.0 in the app directory (here a version 1 one, with a ready
/// policy) binds no profile: the host neither reads, migrates nor rewrites it, the profile starts
/// with no vault, and no MCP approval is carried anywhere.
#[test]
fn the_config_of_an_earlier_version_is_never_migrated_and_binds_no_profile() {
    let tmp = TempDir::new();
    let a = tmp.vault("a.sqlite3");
    let vault_before = std::fs::read(&a).unwrap();
    PolicyStore::new(tmp.app()).unwrap().initialize().unwrap();
    legacy(&tmp, &a);
    let config_before = std::fs::read(tmp.app().join("config.json")).unwrap();
    host(
        &tmp,
        &[json!({ "type": "host_capabilities", "requestId": "c" })],
    );
    let shown = status(&tmp);
    assert_eq!(shown["state"], "not_configured", "{shown}");
    assert_eq!(shown["publication"], Value::Null);
    assert_eq!(shown["vaultPath"], Value::Null);
    assert!(!tmp.profile().join("config.json").exists());
    assert_eq!(
        std::fs::read(tmp.app().join("config.json")).unwrap(),
        config_before
    );
    assert_eq!(
        std::fs::read(&a).unwrap(),
        vault_before,
        "the vault is not changed"
    );
}

/// The same without a policy, and then with the old vault opened again by hand: it is selected
/// like any vault, with MCP access not approved.
#[test]
fn a_vault_of_an_earlier_version_is_selected_again_only_by_hand_and_unpublished() {
    let tmp = TempDir::new();
    let a = tmp.vault("a.sqlite3");
    legacy(&tmp, &a);
    let config_before = std::fs::read(tmp.app().join("config.json")).unwrap();
    assert_eq!(status(&tmp)["state"], "not_configured");
    assert!(
        !tmp.app().join("policy.json").exists(),
        "the policy is never initialized"
    );
    let opened = &host(
        &tmp,
        &[json!({ "type": "vault_open", "requestId": "o", "path": a })],
    )[0];
    assert_eq!(opened["ok"], true, "{opened}");
    assert_eq!(opened["status"]["publication"], "pending");
    assert_eq!(
        tmp.config().publication.unwrap().state,
        PublicationState::Pending
    );
    assert_eq!(
        std::fs::read(tmp.app().join("config.json")).unwrap(),
        config_before
    );
    // Even with a policy, no new MCP approval is recorded until Slice 2 decides which vault MCP
    // reads: an explicit refusal, and the vault stays pending.
    PolicyStore::new(tmp.app()).unwrap().initialize().unwrap();
    let refused = &host(
        &tmp,
        &[
            json!({ "type": "vault_publication_confirm", "requestId": "p", "expectedVaultToken": opened["status"]["vaultToken"] }),
        ],
    )[0];
    assert_eq!(
        refused,
        &json!({ "ok": false, "type": "vault_result", "requestId": "p", "error": "mcp_target_pending" })
    );
    assert_eq!(
        tmp.config().publication.unwrap().state,
        PublicationState::Pending
    );
    assert_eq!(status(&tmp)["publication"], "pending");
}

#[test]
fn a_damaged_config_is_reported_and_never_migrated_or_rewritten() {
    let tmp = TempDir::new();
    std::fs::create_dir_all(tmp.profile()).unwrap();
    let path = tmp.profile().join("config.json");
    std::fs::write(&path, br#"{"version":1,"activeVault":"#).unwrap();
    assert_eq!(status(&tmp)["state"], "config_invalid");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        br#"{"version":1,"activeVault":"#
    );
}

/// Several host processes switch the active vault at the same time while this process reads the
/// config: every switch either completes or is refused (`vault_busy`), and the config is always
/// one complete, valid version 2 file.
#[test]
fn concurrent_host_processes_switching_vaults_never_leave_a_partial_config() {
    let tmp = TempDir::new();
    let (a, b) = (tmp.vault("a.sqlite3"), tmp.vault("b.sqlite3"));
    host(
        &tmp,
        &[json!({ "type": "vault_open", "requestId": "o", "path": a })],
    );
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (app, stop) = (tmp.profile(), stop.clone());
        std::thread::spawn(move || {
            let mut reads = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                match active_vault::read_config(&app) {
                    Ok(Some(config)) => {
                        assert_eq!(config.version, active_vault::CONFIG_VERSION);
                        reads += 1;
                    }
                    Err(active_vault::ConfigError::Io) => {}
                    other => panic!("{other:?}"),
                }
            }
            reads
        })
    };
    let processes: Vec<_> = (0..8)
        .map(|i| {
            let target = if i % 2 == 0 { b.clone() } else { a.clone() };
            let dir = tmp.0.clone();
            std::thread::spawn(move || {
                host_in(
                    &dir,
                    &[json!({ "type": "vault_open", "requestId": "o", "path": target })],
                )[0]
                .clone()
            })
        })
        .collect();
    for process in processes {
        let reply = process.join().unwrap();
        assert!(
            reply["ok"] == true || reply["error"] == "vault_busy",
            "{reply}"
        );
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(reader.join().unwrap() > 0);
    let config = tmp.config();
    let active = PathBuf::from(&config.active_vault);
    assert!(active.ends_with("a.sqlite3") || active.ends_with("b.sqlite3"));
    let publication = config.publication.unwrap();
    assert_eq!(
        publication.vault_token,
        active_vault::vault_token(&active).unwrap()
    );
    assert_eq!(publication.state, PublicationState::Pending);
    let leftovers: Vec<_> = std::fs::read_dir(tmp.profile())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

// --- F-02: policy edits keep the publication, an initialization withdraws it -------------------

fn one(tmp: &TempDir, message: Value) -> Value {
    host(tmp, &[message]).remove(0)
}
fn start_policy(tmp: &TempDir) -> Value {
    let draft: Value = serde_json::from_str(memocampus_native_host::policy::DEFAULT_JSON).unwrap();
    one(
        tmp,
        json!({ "type": "policy_start", "requestId": "p", "policy": draft }),
    )
}

/// The active vault `a`, confirmed for MCP, with an initialized policy. Issue #105, Slice 1: the
/// product records no new approval, so the approval is written as an earlier host wrote it.
fn published(tmp: &TempDir) -> (PathBuf, String) {
    let a = tmp.vault("a.sqlite3");
    let opened = one(
        tmp,
        json!({ "type": "vault_open", "requestId": "o", "path": a }),
    );
    let token = opened["status"]["vaultToken"].as_str().unwrap().to_owned();
    assert_eq!(start_policy(tmp)["ok"], true);
    common::confirm_publication(&tmp.app());
    assert_eq!(status(tmp)["publication"], "confirmed");
    (a, token)
}

fn lose_policy(tmp: &TempDir) {
    for name in ["policy.json", "policy.initialized"] {
        std::fs::remove_file(tmp.app().join(name)).unwrap();
    }
}

fn publication(tmp: &TempDir) -> (String, PublicationState) {
    let publication = tmp.config().publication.unwrap();
    (publication.vault_token, publication.state)
}

#[test]
fn ordinary_policy_edits_keep_the_vault_published() {
    let tmp = TempDir::new();
    let (_, token) = published(&tmp);
    // One URL hidden from MCP, then published again (the side panel's item actions).
    for action in ["save_but_no_mcp", "publish"] {
        let url = "https://forum.test/thread/1";
        let preview = one(
            &tmp,
            json!({ "type": "policy_item_preview", "requestId": "p", "url": url, "action": action }),
        );
        let applied = one(
            &tmp,
            json!({ "type": "policy_item_apply", "requestId": "a", "url": url, "action": action, "expectedEtag": preview["etag"] }),
        );
        assert_eq!(applied["ok"], true, "{applied}");
    }
    // The whole policy stored again from the settings page.
    let current = one(&tmp, json!({ "type": "policy_get", "requestId": "g" }));
    let applied = one(
        &tmp,
        json!({ "type": "policy_apply", "requestId": "a", "expectedEtag": current["etag"], "policy": current["policy"] }),
    );
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["revision"], 4);
    // Asking to initialize an initialized policy changes nothing.
    assert_eq!(
        one(
            &tmp,
            json!({ "type": "policy_initialize", "requestId": "i" })
        )["error"],
        "policy_start_required"
    );
    assert_eq!(publication(&tmp), (token, PublicationState::Confirmed));
    assert_eq!(status(&tmp)["publication"], "confirmed");
}

/// Issue #105: the policy is shared by every profile, so a new one withdraws every profile's
/// approval, not only that of the profile that starts it.
#[test]
fn starting_a_policy_again_withdraws_the_publication() {
    let tmp = TempDir::new();
    let (_, token) = published(&tmp);
    let b = tmp.vault("b.sqlite3");
    let other = common::exchange_scoped(
        &tmp.app(),
        common::OTHER_SCOPE,
        |_| {},
        &[json!({ "type": "vault_open", "requestId": "o", "path": b })],
    );
    assert_eq!(other[0]["ok"], true, "{}", other[0]);
    common::confirm_publication_in(&tmp.app(), common::OTHER_SCOPE);
    let other_config = || {
        active_vault::read_config(&common::profile_dir_of(&tmp.app(), common::OTHER_SCOPE))
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        other_config().publication.unwrap().state,
        PublicationState::Confirmed
    );
    lose_policy(&tmp);
    let reply = start_policy(&tmp);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["revision"], 1);
    assert_eq!(
        publication(&tmp),
        (token.clone(), PublicationState::Pending)
    );
    let shown = status(&tmp);
    assert_eq!(shown["publication"], "pending");
    assert_eq!(shown["vaultToken"], token.as_str());
    // A host restart does not bring the approval back.
    host(
        &tmp,
        &[json!({ "type": "host_capabilities", "requestId": "c" })],
    );
    assert_eq!(
        publication(&tmp),
        (token.clone(), PublicationState::Pending)
    );
    assert_eq!(
        other_config().publication.unwrap().state,
        PublicationState::Pending
    );
    // Confirming again waits for Slice 2 (`mcp_target_pending`): nothing is recorded.
    let again = one(
        &tmp,
        json!({ "type": "vault_publication_confirm", "requestId": "c", "expectedVaultToken": token }),
    );
    assert_eq!(again["error"], "mcp_target_pending", "{again}");
    assert_eq!(publication(&tmp), (token, PublicationState::Pending));
}

/// Another process holds the config lock for longer than the host waits: the initialization is
/// refused with nothing written, and its retry ends pending.
#[cfg(windows)]
#[test]
fn an_initialization_that_cannot_withdraw_writes_no_policy() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new();
    let (_, token) = published(&tmp);
    lose_policy(&tmp);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(tmp.profile().join("config.lock"))
        .unwrap();
    let refused = start_policy(&tmp);
    drop(held);
    assert_eq!(refused["error"], "policy_busy", "{refused}");
    assert!(!tmp.app().join("policy.json").exists());
    assert!(!tmp.app().join("policy.initialized").exists());
    assert_eq!(start_policy(&tmp)["ok"], true);
    assert_eq!(publication(&tmp), (token, PublicationState::Pending));
}
