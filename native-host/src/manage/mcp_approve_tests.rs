//! Issue #105, Slice 2A: approving a vault for an MCP instance, and withdrawing approvals (new and
//! v0.1.0's). Temporary app directories and synthetic vaults only; encrypted vaults use this Windows
//! user's DPAPI through the temporary app directory's key store.

use super::*;
use crate::dialog::Dialogs;
use crate::vault::tests::TempDir;
use crate::vault::{Session, Withdrawal};
use memocampus_native_host::mcp_publication::{admit, GateError};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

const SCOPE: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";
const OTHER: &str = "c0ffee00-1234-4abc-8def-0123456789ab";
const INSTANCE: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const SECOND: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

struct NoDialogs;

impl Dialogs for NoDialogs {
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

fn app(tmp: &TempDir) -> PathBuf {
    tmp.env().app_dir.unwrap()
}

/// The environment an approval is made in: the app directory, no profile of its own.
fn approver(tmp: &TempDir) -> Environment {
    Environment {
        profile_dir: None,
        ..tmp.env()
    }
}

fn send(session: &mut Session, message: Value) -> Value {
    let mut message = message;
    message["requestId"] = "r".into();
    super::super::handle(session, &NoDialogs, &message)
}

fn ok(reply: Value) -> Value {
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

fn init_policy(tmp: &TempDir) {
    PolicyStore::new(app(tmp)).unwrap().initialize().unwrap();
}

fn profile(tmp: &TempDir, scope: &str) -> Session {
    Session::new(tmp.profile_env(scope))
}

fn plain(tmp: &TempDir, session: &mut Session, name: &str) -> PathBuf {
    let path = tmp.0.join(name);
    ok(send(
        session,
        json!({ "type": "vault_create", "path": path }),
    ));
    path
}

fn approvals_bytes(tmp: &TempDir) -> Option<Vec<u8>> {
    fs::read(app(tmp).join(mcp_publication::FILE_NAME)).ok()
}

#[test]
fn a_vault_chrome_uses_and_one_it_left_are_both_approved_for_their_instance_only() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let earlier = plain(&tmp, &mut session, "earlier.sqlite3");
    let active = plain(&tmp, &mut session, "active.sqlite3");
    let env = approver(&tmp);
    let first = grant(&env, &id(INSTANCE), &active).unwrap();
    assert_eq!(first.mode, VaultMode::Plain);
    let second = grant(&env, &id(SECOND), &earlier).unwrap();
    assert_ne!(first.generation, second.generation);
    let app = app(&tmp);
    assert!(admit(&app, &id(INSTANCE), &active).is_ok());
    assert!(admit(&app, &id(SECOND), &earlier).is_ok());
    assert_eq!(
        admit(&app, &id(INSTANCE), &earlier),
        Err(GateError::NotApproved)
    );
    // Chrome switching its vault changes nothing for MCP.
    ok(send(
        &mut session,
        json!({ "type": "vault_open", "path": earlier }),
    ));
    assert_eq!(
        admit(&app, &id(INSTANCE), &active)
            .unwrap()
            .generation
            .as_str(),
        first.generation
    );
    // Nothing of the profile's config was touched by approving.
    let config = memocampus_native_host::active_vault::read_config(
        tmp.profile_env(SCOPE).profile_dir.as_ref().unwrap(),
    )
    .unwrap()
    .unwrap();
    assert_ne!(
        config.publication.map(|p| p.state),
        Some(memocampus_native_host::active_vault::PublicationState::Confirmed)
    );
}

#[test]
fn an_encrypted_vault_is_approved_with_its_id_and_only_with_its_key() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let path = tmp.0.join("enc.sqlite3");
    let begun = ok(send(
        &mut session,
        json!({ "type": "vault_create_encrypted", "path": path }),
    ));
    ok(send(
        &mut session,
        json!({ "type": "vault_create_encrypted_commit", "recoverySpell": begun["recoverySpell"] }),
    ));
    let approval = grant(&approver(&tmp), &id(INSTANCE), &path).unwrap();
    assert_eq!(approval.mode, VaultMode::Encrypted);
    let vault_id = approval.vault_id.unwrap();
    // Without this user's key entry it cannot be verified, so it is not approved.
    let entry = memocampus_native_host::secure_vault::key_store::entry_path(&app(&tmp), &vault_id);
    let saved = fs::read(&entry).unwrap();
    fs::remove_file(&entry).unwrap();
    let before = approvals_bytes(&tmp);
    assert_eq!(
        grant(&approver(&tmp), &id(SECOND), &path).unwrap_err(),
        ApproveError::Vault(VaultError::KeyUnavailable)
    );
    assert_eq!(
        ApproveError::Vault(VaultError::KeyUnavailable).code(),
        VaultError::KeyUnavailable.code()
    );
    assert_eq!(approvals_bytes(&tmp), before, "nothing recorded");
    fs::write(&entry, saved).unwrap();
}

#[test]
fn work_in_progress_is_never_approved_even_after_a_crash() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let source = plain(&tmp, &mut session, "source.sqlite3");
    let token =
        send(&mut session, json!({ "type": "vault_status" }))["status"]["vaultToken"].clone();
    let converted = tmp.0.join("converted.sqlite3");
    let started = ok(send(
        &mut session,
        json!({ "type": "vault_convert_start", "direction": "encrypt", "expectedVaultToken": token, "path": converted }),
    ));
    ok(send(
        &mut session,
        json!({ "type": "vault_convert_confirm", "recoverySpell": started["recoverySpell"] }),
    ));
    assert!(converted.exists());
    let env = approver(&tmp);
    // The conversion's output, not activated yet: a reservation (as after a crash: only its
    // manifest is read), whichever profile asks, by its name or by another.
    assert_eq!(
        grant(&env, &id(INSTANCE), &converted).unwrap_err(),
        ApproveError::Vault(VaultError::WorkInProgress)
    );
    let alias = tmp.0.join("alias.sqlite3");
    fs::hard_link(&converted, &alias).unwrap();
    assert_eq!(
        grant(&env, &id(INSTANCE), &alias).unwrap_err(),
        ApproveError::Vault(VaultError::WorkInProgress)
    );
    fs::remove_file(&alias).unwrap();
    // A work file by its name.
    let partial = tmp.0.join("x.sqlite3.partial");
    fs::copy(&source, &partial).unwrap();
    assert_eq!(
        grant(&env, &id(INSTANCE), &partial).unwrap_err(),
        ApproveError::Vault(VaultError::WorkInProgress)
    );
    assert_eq!(
        approvals_bytes(&tmp),
        None,
        "nothing approved, nothing written"
    );
    // The source is no reservation: a finished vault is approved as it is.
    assert!(grant(&env, &id(INSTANCE), &source).is_ok());
    // Once the conversion is completed, its output is a vault like any other, approved only by its
    // own grant (the source's approval names another file).
    ok(send(
        &mut session,
        json!({ "type": "vault_convert_activate", "expectedVaultToken": started["vaultToken"] }),
    ));
    let app = app(&tmp);
    assert_eq!(
        admit(&app, &id(INSTANCE), &converted),
        Err(GateError::NotApproved)
    );
    assert!(grant(&env, &id(INSTANCE), &converted).is_ok());
    assert_eq!(
        admit(&app, &id(INSTANCE), &source),
        Err(GateError::NotApproved),
        "one target per instance"
    );
}

#[test]
fn a_restored_vault_is_approved_only_after_its_activation_and_never_by_the_original() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let original = plain(&tmp, &mut session, "original.sqlite3");
    let env = approver(&tmp);
    grant(&env, &id(INSTANCE), &original).unwrap();
    let dir = tmp.0.join("backups");
    fs::create_dir_all(&dir).unwrap();
    let token =
        send(&mut session, json!({ "type": "vault_status" }))["status"]["vaultToken"].clone();
    let made = ok(send(
        &mut session,
        json!({ "type": "vault_backup", "directory": dir, "expectedVaultToken": token }),
    ));
    let restored = tmp.0.join("restored.sqlite3");
    let reply = ok(send(
        &mut session,
        json!({ "type": "vault_restore", "backupPath": made["backupPath"], "path": restored }),
    ));
    assert_eq!(
        grant(&env, &id(SECOND), &restored).unwrap_err(),
        ApproveError::Vault(VaultError::WorkInProgress)
    );
    ok(send(
        &mut session,
        json!({ "type": "vault_restore_activate", "expectedVaultToken": reply["vaultToken"] }),
    ));
    let app = app(&tmp);
    // The restored file is another vault: the original's approval does not reach it.
    assert_eq!(
        admit(&app, &id(INSTANCE), &restored),
        Err(GateError::NotApproved)
    );
    assert!(grant(&env, &id(SECOND), &restored).is_ok());
    assert!(admit(&app, &id(INSTANCE), &original).is_ok());
}

#[test]
fn another_profiles_damaged_state_or_a_missing_policy_approves_nothing() {
    let tmp = TempDir::new();
    let mut session = profile(&tmp, SCOPE);
    let vault = plain(&tmp, &mut session, "v.sqlite3");
    let env = approver(&tmp);
    // No policy: there is no basis for what MCP shows, so nothing is approved.
    assert_eq!(
        grant(&env, &id(INSTANCE), &vault).unwrap_err(),
        ApproveError::Policy(StoreError::Missing)
    );
    assert_eq!(approvals_bytes(&tmp), None);
    init_policy(&tmp);
    // A profile whose work state cannot be read: what it reserves cannot be told.
    let other = tmp.profile_env(OTHER).profile_dir.unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("vault-restore.json"), "{ damaged").unwrap();
    assert_eq!(
        grant(&env, &id(INSTANCE), &vault).unwrap_err(),
        ApproveError::Vault(VaultError::BindingUnverifiable)
    );
    fs::remove_file(other.join("vault-restore.json")).unwrap();
    // Missing files and network paths are no vault to approve.
    assert_eq!(
        grant(&env, &id(INSTANCE), &tmp.0.join("none.sqlite3")).unwrap_err(),
        ApproveError::Vault(VaultError::Missing)
    );
    assert_eq!(
        grant(&env, &id(INSTANCE), Path::new(r"\\server\share\v.sqlite3")).unwrap_err(),
        ApproveError::LocationRejected
    );
    assert_eq!(approvals_bytes(&tmp), None);
    assert!(grant(&env, &id(INSTANCE), &vault).is_ok());
}

#[test]
fn a_policy_initialization_withdraws_every_approval_and_stops_on_a_damaged_file() {
    use crate::policy_gate::PolicyGate;
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let vault = plain(&tmp, &mut session, "v.sqlite3");
    let env = approver(&tmp);
    grant(&env, &id(INSTANCE), &vault).unwrap();
    grant(&env, &id(SECOND), &vault).unwrap();
    let app = app(&tmp);
    let lose_policy = || {
        for name in ["policy.json", "policy.initialized"] {
            fs::remove_file(app.join(name)).unwrap();
        }
    };
    let initialize = || {
        PolicyGate::with_store_in(
            PolicyStore::new(app.clone()).unwrap(),
            tmp.profile_env(SCOPE),
        )
        .handle(&json!({ "type": "policy_initialize", "requestId": "i" }))
    };
    // A damaged approvals file stops the initialization: nothing is written, the file stays.
    lose_policy();
    let good = fs::read(app.join(mcp_publication::FILE_NAME)).unwrap();
    fs::write(app.join(mcp_publication::FILE_NAME), "{ damaged").unwrap();
    assert_eq!(initialize()["ok"], false);
    assert!(!app.join("policy.json").exists(), "not initialized");
    assert_eq!(
        fs::read(app.join(mcp_publication::FILE_NAME)).unwrap(),
        b"{ damaged"
    );
    // Repaired: the initialization withdraws both approvals before the policy is written.
    fs::write(app.join(mcp_publication::FILE_NAME), &good).unwrap();
    assert_eq!(initialize()["ok"], true);
    assert!(mcp_publication::read(&app).unwrap().is_empty());
    for instance in [INSTANCE, SECOND] {
        assert_eq!(
            admit(&app, &id(instance), &vault),
            Err(GateError::NotApproved)
        );
    }
    // Approving again is a new approval under the new policy.
    assert!(grant(&env, &id(INSTANCE), &vault).is_ok());
}

/// v0.1.0's config.json, in the app directory, naming `vault` with publication `state`.
fn legacy_config(tmp: &TempDir, vault: &Path, state: &str) -> Vec<u8> {
    let app = app(tmp);
    fs::create_dir_all(&app).unwrap();
    let text = json!({
        "version": 2, "activeVault": vault, "mode": "plain", "locationApproved": true,
        "publication": {
            "vaultToken": memocampus_native_host::active_vault::vault_token(vault).unwrap(),
            "state": state, "policyRevision": 3,
        },
    })
    .to_string();
    fs::write(app.join("config.json"), &text).unwrap();
    text.into_bytes()
}

#[test]
fn the_v0_1_0_publication_is_set_back_to_pending_and_nothing_else_changes() {
    let tmp = TempDir::new();
    let vault = tmp.0.join("old.sqlite3");
    crate::vault::create_vault(&vault).unwrap();
    let vault_before = fs::read(&vault).unwrap();
    let env = approver(&tmp);
    // No config: nothing withdrawn, nothing made.
    assert_eq!(withdraw(&env), Withdrawal::NothingPublished);
    assert!(!app(&tmp).exists());
    let written = legacy_config(&tmp, &vault, "confirmed");
    assert_eq!(withdraw(&env), Withdrawal::Withdrawn);
    // Exactly the state changed (and the informational revision went); every other field, as
    // v0.1.0 wrote it.
    let mut expected: Value = serde_json::from_slice(&written).unwrap();
    expected["publication"]["state"] = "pending".into();
    expected["publication"]
        .as_object_mut()
        .unwrap()
        .remove("policyRevision");
    let now: Value =
        serde_json::from_slice(&fs::read(app(&tmp).join("config.json")).unwrap()).unwrap();
    assert_eq!(now, expected);
    let config = memocampus_native_host::active_vault::read_config(&app(&tmp))
        .unwrap()
        .unwrap();
    let publication = config.publication.clone().unwrap();
    assert_eq!(
        publication.state,
        memocampus_native_host::active_vault::PublicationState::Pending
    );
    assert_eq!(
        publication.vault_token,
        memocampus_native_host::active_vault::vault_token(&vault).unwrap()
    );
    assert_eq!(PathBuf::from(&config.active_vault), vault);
    assert!(config.location_approved);
    assert_eq!(config.mode, VaultMode::Plain);
    // Again: nothing more to do, nothing rewritten.
    let after = fs::read(app(&tmp).join("config.json")).unwrap();
    assert_eq!(withdraw(&env), Withdrawal::NothingPublished);
    assert_eq!(fs::read(app(&tmp).join("config.json")).unwrap(), after);
    // A version 1 config and a damaged one are left exactly as they are.
    for text in [
        json!({"version": 1, "activeVault": vault}).to_string(),
        "{ damaged".to_owned(),
    ] {
        fs::write(app(&tmp).join("config.json"), &text).unwrap();
        assert_eq!(withdraw(&env), Withdrawal::NothingPublished);
        assert_eq!(
            fs::read_to_string(app(&tmp).join("config.json")).unwrap(),
            text
        );
    }
    assert_eq!(fs::read(&vault).unwrap(), vault_before);
    // It never becomes a new approval.
    assert_eq!(approvals_bytes(&tmp), None);
}

fn withdraw(env: &Environment) -> Withdrawal {
    crate::vault::withdraw_legacy_publication(env).unwrap()
}

#[test]
fn a_withdrawal_that_cannot_be_made_is_reported_and_done_on_a_retry() {
    let tmp = TempDir::new();
    let vault = tmp.0.join("old.sqlite3");
    crate::vault::create_vault(&vault).unwrap();
    let written = legacy_config(&tmp, &vault, "confirmed");
    let env = approver(&tmp);
    // Another process holds the directory's config lock (as v0.1.0 or a crash-free writer would).
    let root = Environment {
        profile_dir: env.app_dir.clone(),
        ..env.clone()
    };
    let held = crate::vault::ConfigLock::acquire(&root).unwrap();
    let failed = std::thread::spawn({
        let env = env.clone();
        move || crate::vault::withdraw_legacy_publication(&env)
    })
    .join()
    .unwrap();
    assert_eq!(failed, Err(VaultError::Busy));
    assert_eq!(fs::read(app(&tmp).join("config.json")).unwrap(), written);
    drop(held);
    assert_eq!(withdraw(&env), Withdrawal::Withdrawn);
}

/// Round 1, F-01 through the real grant: a credential issued under X never serves Y, whatever
/// happened in between.
#[test]
fn a_token_issued_for_one_vault_never_serves_the_next_one() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let x = plain(&tmp, &mut session, "x.sqlite3");
    let y = plain(&tmp, &mut session, "y.sqlite3");
    let env = approver(&tmp);
    let app = app(&tmp);
    let token = id(INSTANCE).token_path(&app);
    let issue = || {
        fs::create_dir_all(token.parent().unwrap()).unwrap();
        fs::write(&token, "issued").unwrap();
    };
    // X approved, token issued, revoked, Y approved.
    grant(&env, &id(INSTANCE), &x).unwrap();
    issue();
    assert_eq!(revoke(&app, &id(INSTANCE)), Ok(true));
    assert!(!token.exists());
    grant(&env, &id(INSTANCE), &y).unwrap();
    assert!(!token.exists());
    // Withdrawn by a policy initialization's withdrawal, then another vault approved.
    issue();
    assert_eq!(withdraw_all(&app), Ok(1));
    assert!(!token.exists());
    grant(&env, &id(INSTANCE), &x).unwrap();
    assert!(!token.exists());
    // Directly re-approved, the very same vault: the token stays (the generation changes).
    issue();
    let before = admit(&app, &id(INSTANCE), &x).unwrap();
    grant(&env, &id(INSTANCE), &x).unwrap();
    assert!(token.exists());
    assert_ne!(
        admit(&app, &id(INSTANCE), &x).unwrap().generation,
        before.generation
    );
    // Retargeted: gone.
    grant(&env, &id(INSTANCE), &y).unwrap();
    assert!(!token.exists());
}

/// Round 1, F-04: a network, device or volume path is refused from its text, before any file
/// system call (none of these names is ever looked up: an unreachable name would stall, not fail).
#[test]
fn a_path_that_is_not_on_a_local_drive_is_refused_before_it_is_touched() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let env = approver(&tmp);
    for path in [
        r"\\unreachable.invalid\share\v.sqlite3",
        r"//unreachable.invalid/share/v.sqlite3",
        r"\\?\UNC\unreachable.invalid\share\v.sqlite3",
        r"\\.\C:\v.sqlite3",
        r"\\?\GLOBALROOT\Device\Mup\unreachable.invalid\share\v.sqlite3",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\v.sqlite3",
        r"C:\x\NUL",
        r"relative.sqlite3",
    ] {
        assert_eq!(
            grant(&env, &id(INSTANCE), Path::new(path)).unwrap_err(),
            ApproveError::LocationRejected,
            "{path}"
        );
    }
    assert_eq!(approvals_bytes(&tmp), None);
}

/// A file replaced after its verification, before the record: what is recorded is the identity of
/// the file that was verified, so the replacement is never read under it.
#[test]
fn a_file_replaced_while_it_is_approved_is_not_what_the_approval_admits() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let vault = plain(&tmp, &mut session, "v.sqlite3");
    let other = plain(&tmp, &mut session, "other.sqlite3");
    let aside = tmp.0.join("aside.sqlite3");
    BEFORE_RECORD.with(|hook| {
        let (vault, other, aside) = (vault.clone(), other.clone(), aside.clone());
        *hook.borrow_mut() = Some(Box::new(move || {
            fs::rename(&vault, &aside).unwrap();
            fs::copy(&other, &vault).unwrap();
        }));
    });
    let approval = grant(&approver(&tmp), &id(INSTANCE), &vault).unwrap();
    assert_eq!(
        approval.vault_token,
        memocampus_native_host::active_vault::vault_token(&aside).unwrap(),
        "the verified file's identity"
    );
    assert_eq!(
        admit(&app(&tmp), &id(INSTANCE), &vault),
        Err(GateError::NotApproved)
    );
}

/// A grant meets a policy initialization (its write lock), a starting server or another writer
/// (the approvals lock): it never waits on the policy, reports what held it, and records nothing;
/// done once the lock is free.
#[test]
fn a_grant_that_meets_a_held_lock_records_nothing_and_succeeds_after() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    let mut session = profile(&tmp, SCOPE);
    let vault = plain(&tmp, &mut session, "v.sqlite3");
    let env = approver(&tmp);
    let app = app(&tmp);
    // A policy initialization in progress: refused at once (one try, no wait).
    let started = std::time::Instant::now();
    let writing = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(app.join("policy.lock"))
        .unwrap();
    writing.try_lock().unwrap();
    let refused = std::thread::scope(|scope| {
        scope
            .spawn(|| grant(&env, &id(INSTANCE), &vault))
            .join()
            .unwrap()
    });
    drop(writing);
    assert_eq!(refused.unwrap_err(), ApproveError::Policy(StoreError::Busy));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "never waited"
    );
    assert_eq!(approvals_bytes(&tmp), None);
    // Another holder of the approvals lock beyond the timeout: busy, nothing recorded.
    let held = mcp_publication::WriteHold::acquire(&app).unwrap();
    let busy = std::thread::scope(|scope| {
        scope
            .spawn(|| grant(&env, &id(INSTANCE), &vault))
            .join()
            .unwrap()
    });
    assert_eq!(
        busy.unwrap_err(),
        ApproveError::Publications(PublicationError::Busy)
    );
    assert_eq!(approvals_bytes(&tmp), None);
    drop(held);
    assert!(grant(&env, &id(INSTANCE), &vault).is_ok());
}
