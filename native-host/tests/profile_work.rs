//! Issue #105, Slice 1 review (CRITICAL-1/2, HIGH-1, MEDIUM-3), through the real host binary: what a
//! profile's unfinished creation, restore or conversion reserves is never selected by another
//! profile, nor by the same profile except by completing it; a discard or cancel never removes a
//! vault or key any profile holds; a refused step leaves no file and changes no key. Temporary app
//! directories and synthetic vaults only.

mod common;

use common::{OTHER_SCOPE, SCOPE};
use memocampus_native_host::active_vault::{self, Config, VaultMode};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-work-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn app(&self) -> PathBuf {
        self.0.join("app")
    }

    fn profile(&self, scope: &str) -> PathBuf {
        common::profile_dir_of(&self.app(), scope)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn one(tmp: &TempDir, scope: &str, message: Value) -> Value {
    let mut message = message;
    if message.get("requestId").is_none() {
        message["requestId"] = "r".into();
    }
    let workdir = tmp.0.clone();
    common::exchange_scoped(
        &tmp.app(),
        scope,
        |command| {
            command.current_dir(&workdir);
        },
        &[message],
    )
    .remove(0)
}

fn ok(reply: Value) -> Value {
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

fn open(tmp: &TempDir, scope: &str, path: &Path) -> Value {
    one(tmp, scope, json!({ "type": "vault_open", "path": path }))
}

fn create_plain(tmp: &TempDir, scope: &str, path: &Path) -> Value {
    ok(one(
        tmp,
        scope,
        json!({ "type": "vault_create", "path": path }),
    ))
}

fn token_of(tmp: &TempDir, scope: &str) -> Value {
    one(tmp, scope, json!({ "type": "vault_status" }))["status"]["vaultToken"].clone()
}

fn manifest(tmp: &TempDir, scope: &str, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(tmp.profile(scope).join(name)).unwrap()).unwrap()
}

fn keys(tmp: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(tmp.app().join("keys"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Names `path` as the active vault of `scope` in its config, as a host would have written it: the
/// state a profile can be in after a crash, or that an earlier build may have left.
fn bind(tmp: &TempDir, scope: &str, path: &Path, mode: VaultMode, vault_id: Option<&str>) {
    let dir = tmp.profile(scope);
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = Config::new(path.to_string_lossy().into_owned(), false, mode);
    if let Some(id) = vault_id {
        config.vault_id = Some(serde_json::from_value(json!(id)).unwrap());
    }
    std::fs::write(dir.join("config.json"), config.to_bytes()).unwrap();
}

/// Refused for this profile's own unfinished work: by the reserved claim (`vault_work_file`) or by
/// the conversion's own earlier check (`vault_convert_pending`).
fn refused_own(reply: &Value) {
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(
        ["vault_work_file", "vault_convert_pending"].contains(&reply["error"].as_str().unwrap()),
        "{reply}"
    );
}

fn refused(reply: &Value, code: &str) {
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"], code, "{reply}");
}

// --- Conversion (CRITICAL-1) ------------------------------------------------------------------------

#[test]
fn a_conversion_output_is_never_selected_but_by_its_activation_and_its_discard_spares_what_others_hold(
) {
    let tmp = TempDir::new();
    let source = tmp.0.join("plain.sqlite3");
    create_plain(&tmp, SCOPE, &source);
    let target = tmp.0.join("converted.sqlite3");
    let started = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_start", "direction": "encrypt", "expectedVaultToken": token_of(&tmp, SCOPE), "path": target }),
    ));
    let spell = started["recoverySpell"].as_str().unwrap().to_owned();
    let work = PathBuf::from(
        manifest(&tmp, SCOPE, "vault-convert.json")["work"]
            .as_str()
            .unwrap(),
    );
    assert!(work.exists());
    // The work file, by its name or by a hard link, is held: not by another profile, not by its own.
    let alias = tmp.0.join("alias-of-work.sqlite3");
    std::fs::hard_link(&work, &alias).unwrap();
    // By its own name the reserved work-file form refuses it already (`vault_work_file`).
    assert_eq!(open(&tmp, OTHER_SCOPE, &work)["ok"], false);
    refused(
        &open(&tmp, OTHER_SCOPE, &alias),
        "vault_in_use_by_other_profile",
    );
    refused_own(&open(&tmp, SCOPE, &alias));
    std::fs::remove_file(&alias).unwrap();
    // Confirmed: the output has its final name, still not activated, still held.
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_confirm", "recoverySpell": spell }),
    ));
    assert!(target.exists());
    let upper = PathBuf::from(target.to_string_lossy().to_uppercase());
    for path in [&target, &upper] {
        refused(
            &open(&tmp, OTHER_SCOPE, path),
            "vault_in_use_by_other_profile",
        );
        refused_own(&open(&tmp, SCOPE, path));
    }
    // Recovery with the spell is a selection too.
    refused(
        &one(
            &tmp,
            OTHER_SCOPE,
            json!({ "type": "vault_recover", "path": target, "recoverySpell": spell }),
        ),
        "vault_in_use_by_other_profile",
    );
    assert!(!tmp.profile(OTHER_SCOPE).join("config.json").exists());
    // The legitimate completion is not blocked by its own reservation.
    let activated = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_activate", "expectedVaultToken": started["vaultToken"] }),
    ));
    assert_eq!(activated["status"]["mode"], "encrypted");
    refused(
        &open(&tmp, OTHER_SCOPE, &target),
        "vault_in_use_by_other_profile",
    );
}

#[test]
fn a_conversion_discard_removes_nothing_another_profile_holds_however_it_came_to_hold_it() {
    let tmp = TempDir::new();
    let source = tmp.0.join("plain.sqlite3");
    create_plain(&tmp, SCOPE, &source);
    let target = tmp.0.join("converted.sqlite3");
    let started = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_start", "direction": "encrypt", "expectedVaultToken": token_of(&tmp, SCOPE), "path": target }),
    ));
    let spell = started["recoverySpell"].as_str().unwrap().to_owned();
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_confirm", "recoverySpell": spell }),
    ));
    let recorded = manifest(&tmp, SCOPE, "vault-convert.json");
    let vault_id = recorded["vaultId"].as_str().unwrap().to_owned();
    // Another profile holds the output (a state an earlier build or a crash may have left).
    bind(
        &tmp,
        OTHER_SCOPE,
        &target,
        VaultMode::Encrypted,
        Some(&vault_id),
    );
    let keys_before = keys(&tmp);
    assert!(
        keys_before.contains(&format!("{vault_id}.json")),
        "{keys_before:?}"
    );
    let before = std::fs::read(&target).unwrap();
    ok(one(&tmp, SCOPE, json!({ "type": "vault_convert_discard" })));
    assert_eq!(
        std::fs::read(&target).unwrap(),
        before,
        "the vault another profile uses stays"
    );
    assert_eq!(keys(&tmp), keys_before, "and so does its key");
    assert!(!tmp.profile(SCOPE).join("vault-convert.json").exists());
}

// --- Restore (CRITICAL-2) -----------------------------------------------------------------------------

fn backup_of(tmp: &TempDir, scope: &str) -> PathBuf {
    let dir = tmp.0.join(format!("backups-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let made = ok(one(
        tmp,
        scope,
        json!({ "type": "vault_backup", "directory": dir, "expectedVaultToken": token_of(tmp, scope) }),
    ));
    PathBuf::from(made["backupPath"].as_str().unwrap())
}

#[test]
fn a_restore_output_is_never_selected_but_by_its_activation_even_after_a_crash() {
    let tmp = TempDir::new();
    create_plain(&tmp, SCOPE, &tmp.0.join("a.sqlite3"));
    let backup = backup_of(&tmp, SCOPE);
    let target = tmp.0.join("restored.sqlite3");
    let restored = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore", "backupPath": backup, "path": target }),
    ));
    // Restored and promoted to its final name, not activated: the user decides later.
    assert_eq!(
        manifest(&tmp, SCOPE, "vault-restore.json")["phase"],
        "restored"
    );
    assert!(target.exists());
    let alias = tmp.0.join("alias-of-restored.sqlite3");
    std::fs::hard_link(&target, &alias).unwrap();
    let upper = PathBuf::from(target.to_string_lossy().to_uppercase());
    for path in [&target, &upper, &alias] {
        refused(
            &open(&tmp, OTHER_SCOPE, path),
            "vault_in_use_by_other_profile",
        );
        refused(&open(&tmp, SCOPE, path), "vault_work_file");
    }
    std::fs::remove_file(&alias).unwrap();
    // The same after a process ended at any later point: the manifest is all that is read.
    refused(
        &open(&tmp, OTHER_SCOPE, &target),
        "vault_in_use_by_other_profile",
    );
    // The activation completes it.
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore_activate", "expectedVaultToken": restored["vaultToken"] }),
    ));
    refused(
        &open(&tmp, OTHER_SCOPE, &target),
        "vault_in_use_by_other_profile",
    );
}

#[test]
fn a_restore_discard_removes_nothing_another_profile_holds() {
    let tmp = TempDir::new();
    create_plain(&tmp, SCOPE, &tmp.0.join("a.sqlite3"));
    let backup = backup_of(&tmp, SCOPE);
    let target = tmp.0.join("restored.sqlite3");
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore", "backupPath": backup, "path": target }),
    ));
    // Another profile holds the output (a state an earlier build or a crash may have left), by its
    // name or by a hard link to it.
    for (holder, held) in [
        (target.clone(), target.clone()),
        (tmp.0.join("theirs.sqlite3"), target.clone()),
    ] {
        if holder != held {
            std::fs::hard_link(&held, &holder).unwrap();
        }
        bind(&tmp, OTHER_SCOPE, &holder, VaultMode::Plain, None);
        let before = std::fs::read(&held).unwrap();
        ok(one(&tmp, SCOPE, json!({ "type": "vault_restore_discard" })));
        assert_eq!(
            std::fs::read(&held).unwrap(),
            before,
            "the vault another profile holds stays"
        );
        assert!(holder.exists());
        // Restored again for the next round.
        if holder == held {
            std::fs::remove_file(tmp.profile(OTHER_SCOPE).join("config.json")).unwrap();
            std::fs::remove_file(&held).unwrap();
            ok(one(
                &tmp,
                SCOPE,
                json!({ "type": "vault_restore", "backupPath": backup, "path": target }),
            ));
        }
    }
    assert!(!tmp.profile(SCOPE).join("vault-restore.json").exists());
}

// --- Encrypted creation (HIGH-1) ----------------------------------------------------------------------

#[test]
fn a_creation_reserves_its_files_and_key_and_its_cancel_spares_what_others_hold() {
    let tmp = TempDir::new();
    let target = tmp.0.join("enc.sqlite3");
    let begun = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted", "path": target }),
    ));
    let pending = tmp.0.join("enc.sqlite3.pending");
    assert!(pending.exists());
    // The target's name, and the pending file under another name, are held.
    refused(
        &one(
            &tmp,
            OTHER_SCOPE,
            json!({ "type": "vault_create", "path": target }),
        ),
        "vault_in_use_by_other_profile",
    );
    assert!(!target.exists(), "a refused creation makes nothing");
    let alias = tmp.0.join("alias-of-pending.sqlite3");
    std::fs::hard_link(&pending, &alias).unwrap();
    refused(
        &open(&tmp, OTHER_SCOPE, &alias),
        "vault_in_use_by_other_profile",
    );
    std::fs::remove_file(&alias).unwrap();
    // Another profile holds a copy of the vault (same salt, so the same key entry).
    let recorded = manifest(&tmp, SCOPE, "vault-create.json");
    let vault_id = recorded["vaultId"].as_str().unwrap().to_owned();
    let copy = tmp.0.join("copy.sqlite3");
    std::fs::copy(&pending, &copy).unwrap();
    bind(
        &tmp,
        OTHER_SCOPE,
        &copy,
        VaultMode::Encrypted,
        Some(&vault_id),
    );
    let keys_before = keys(&tmp);
    assert!(
        keys_before.iter().any(|name| name.starts_with(&vault_id)),
        "{keys_before:?}"
    );
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted_cancel" }),
    ));
    assert_eq!(
        keys(&tmp),
        keys_before,
        "the key another profile's vault uses stays"
    );
    assert!(copy.exists());
    assert!(!pending.exists(), "this creation's own file goes");
    let _ = begun;
}

#[test]
fn a_committed_creation_is_completed_by_its_commit_and_held_afterwards() {
    let tmp = TempDir::new();
    let target = tmp.0.join("enc.sqlite3");
    let begun = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted", "path": target }),
    ));
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted_commit", "recoverySpell": begun["recoverySpell"] }),
    ));
    refused(
        &open(&tmp, OTHER_SCOPE, &target),
        "vault_in_use_by_other_profile",
    );
    refused(
        &one(
            &tmp,
            OTHER_SCOPE,
            json!({ "type": "vault_recover", "path": target, "recoverySpell": begun["recoverySpell"] }),
        ),
        "vault_in_use_by_other_profile",
    );
}

// --- Side effects before the check (MEDIUM-3) ----------------------------------------------------------

#[test]
fn nothing_is_made_where_another_profile_holds_a_missing_vault() {
    let tmp = TempDir::new();
    let path = tmp.0.join("gone.sqlite3");
    create_plain(&tmp, OTHER_SCOPE, &path);
    std::fs::remove_file(&path).unwrap();
    let backup_source = tmp.0.join("mine.sqlite3");
    create_plain(&tmp, SCOPE, &backup_source);
    let backup = backup_of(&tmp, SCOPE);
    let mine_before = std::fs::read(tmp.profile(SCOPE).join("config.json")).unwrap();
    for request in [
        json!({ "type": "vault_create", "path": path }),
        json!({ "type": "vault_create_encrypted", "path": path }),
        json!({ "type": "vault_restore", "backupPath": backup, "path": path }),
    ] {
        refused(
            &one(&tmp, SCOPE, request.clone()),
            "vault_in_use_by_other_profile",
        );
        assert!(!path.exists(), "{request}");
        for leftover in [
            "gone.sqlite3.pending",
            "gone.sqlite3.partial",
            "gone.sqlite3.payload.partial",
        ] {
            assert!(!tmp.0.join(leftover).exists(), "{request}: {leftover}");
        }
    }
    for manifest in [
        "vault-create.json",
        "vault-restore.json",
        "vault-convert.json",
    ] {
        assert!(!tmp.profile(SCOPE).join(manifest).exists(), "{manifest}");
    }
    assert_eq!(
        std::fs::read(tmp.profile(SCOPE).join("config.json")).unwrap(),
        mine_before
    );
}

// --- Other names of a missing vault (re-review NEW-2) ---------------------------------------------------

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

/// Every way of making a vault at `path` is refused with `code`, and nothing is left: no file, no
/// work file, no manifest, no key, this profile's selection unchanged.
fn nothing_made_at(tmp: &TempDir, path: &Path, backup: &Path, code: &str) {
    let mine_before = std::fs::read(tmp.profile(SCOPE).join("config.json")).unwrap();
    let keys_before = keys(tmp);
    let dir = path.parent().unwrap();
    let files_before = std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
    for request in [
        json!({ "type": "vault_create", "path": path }),
        json!({ "type": "vault_create_encrypted", "path": path }),
        json!({ "type": "vault_restore", "backupPath": backup, "path": path }),
    ] {
        refused(&one(tmp, SCOPE, request.clone()), code);
        let files_after = std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
        assert_eq!(files_after, files_before, "{request}: nothing made");
    }
    for manifest in [
        "vault-create.json",
        "vault-restore.json",
        "vault-convert.json",
    ] {
        assert!(!tmp.profile(SCOPE).join(manifest).exists(), "{manifest}");
    }
    assert_eq!(keys(tmp), keys_before);
    assert_eq!(
        std::fs::read(tmp.profile(SCOPE).join("config.json")).unwrap(),
        mine_before
    );
}

fn status_of(tmp: &TempDir, scope: &str) -> Value {
    one(tmp, scope, json!({ "type": "vault_status" }))["status"]["state"].clone()
}

#[cfg(windows)]
#[test]
fn a_missing_vault_of_another_profile_is_held_under_every_name_of_its_place() {
    let tmp = TempDir::new();
    create_plain(&tmp, SCOPE, &tmp.0.join("mine.sqlite3"));
    let backup = backup_of(&tmp, SCOPE);

    // 1. B's missing vault, its directory gone and made again as a junction to another one: the
    //    file there is the one B names.
    let real = tmp.0.join("real");
    let elsewhere = tmp.0.join("elsewhere");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let gone = real.join("gone.sqlite3");
    create_plain(&tmp, OTHER_SCOPE, &gone);
    std::fs::remove_file(&gone).unwrap();
    std::fs::remove_dir(&real).unwrap();
    junction(&real, &elsewhere);
    assert_eq!(status_of(&tmp, OTHER_SCOPE), "missing");
    nothing_made_at(
        &tmp,
        &elsewhere.join("gone.sqlite3"),
        &backup,
        "vault_in_use_by_other_profile",
    );
    nothing_made_at(&tmp, &gone, &backup, "vault_in_use_by_other_profile");
    assert_eq!(status_of(&tmp, OTHER_SCOPE), "missing", "never made ready");

    // 2. B names its missing vault through a junction (an earlier build, or a moved directory):
    //    the real directory's name is held too.
    let target = tmp.0.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let link = tmp.0.join("link");
    junction(&link, &target);
    bind(
        &tmp,
        OTHER_SCOPE,
        &link.join("via-link.sqlite3"),
        VaultMode::Plain,
        None,
    );
    nothing_made_at(
        &tmp,
        &target.join("via-link.sqlite3"),
        &backup,
        "vault_in_use_by_other_profile",
    );
    nothing_made_at(
        &tmp,
        &target.join("VIA-LINK.SQLITE3"),
        &backup,
        "vault_in_use_by_other_profile",
    );

    // 3. B names it with what Win32 drops (an earlier build): the plain name is held.
    bind(
        &tmp,
        OTHER_SCOPE,
        &target.join("dotted.sqlite3. ."),
        VaultMode::Plain,
        None,
    );
    nothing_made_at(
        &tmp,
        &target.join("dotted.sqlite3"),
        &backup,
        "vault_in_use_by_other_profile",
    );

    // 4. A new vault's name that Win32 would open as another is refused outright. (Spaces at the very
    //    end of the request are trimmed as before, so they are given ahead of a dot here.)
    for name in [
        "mine2.sqlite3.",
        "mine2.sqlite3 .",
        "mine2.sqlite3. .",
        "mine2.sqlite3:stream",
    ] {
        nothing_made_at(&tmp, &target.join(name), &backup, "invalid_path");
    }
    assert!(!target.join("mine2.sqlite3").exists());

    // 5. Another vault in the same place is made as before.
    create_plain(&tmp, SCOPE, &target.join("other.sqlite3"));
    create_plain(&tmp, SCOPE, &elsewhere.join("fine.sqlite3"));
}

#[test]
fn a_refused_recovery_changes_no_key() {
    let tmp = TempDir::new();
    // B's encrypted vault, with its key entry.
    let theirs = tmp.0.join("theirs.sqlite3");
    let begun = ok(one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_create_encrypted", "path": theirs }),
    ));
    let spell = begun["recoverySpell"].as_str().unwrap().to_owned();
    ok(one(
        &tmp,
        OTHER_SCOPE,
        json!({ "type": "vault_create_encrypted_commit", "recoverySpell": spell }),
    ));
    let entries: Vec<PathBuf> = std::fs::read_dir(tmp.app().join("keys"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    // An entry this user cannot use (its check value altered): exactly what a recovery replaces.
    for path in &entries {
        let mut entry: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        entry["kcv"] = "0".repeat(64).into();
        std::fs::write(path, entry.to_string()).unwrap();
    }
    let before: Vec<Vec<u8>> = entries
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    // A recovers a copy of it with the right spell: the key it would store is B's key entry.
    let copy = tmp.0.join("copy.sqlite3");
    std::fs::copy(&theirs, &copy).unwrap();
    refused(
        &one(
            &tmp,
            SCOPE,
            json!({ "type": "vault_recover", "path": copy, "recoverySpell": spell }),
        ),
        "vault_in_use_by_other_profile",
    );
    refused(&open(&tmp, SCOPE, &copy), "vault_in_use_by_other_profile");
    let after: Vec<Vec<u8>> = entries
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    assert_eq!(after, before, "no key entry written or replaced");
    assert!(!tmp.profile(SCOPE).join("config.json").exists());
}

// --- Fail closed on what cannot be read (invariant 7) --------------------------------------------------

#[test]
fn a_damaged_manifest_or_config_of_another_profile_refuses_every_selection() {
    let tmp = TempDir::new();
    let a = tmp.0.join("a.sqlite3");
    create_plain(&tmp, SCOPE, &a);
    let b = tmp.0.join("b.sqlite3");
    for (file, text) in [
        ("vault-convert.json", "{ damaged"),
        ("config.json", "{ damaged"),
    ] {
        let dir = tmp.profile(OTHER_SCOPE);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        refused(
            &one(&tmp, SCOPE, json!({ "type": "vault_create", "path": b })),
            "vault_binding_unverifiable",
        );
        assert!(!b.exists(), "{file}");
        std::fs::remove_file(dir.join(file)).unwrap();
    }
    create_plain(&tmp, SCOPE, &b);
}

// --- A completed work's manifest left behind (re-review NEW-1) ---------------------------------------

fn init_policy(tmp: &TempDir) {
    memocampus_native_host::policy_store::PolicyStore::new(tmp.app())
        .unwrap()
        .initialize()
        .unwrap();
}

fn record(tmp: &TempDir, id: &str) {
    ok(one(
        tmp,
        SCOPE,
        json!({ "type": "visit", "id": id, "url": format!("https://{id}.test/"), "title": "T", "incognito": false,
                "visitedAt": "2026-11-20T10:00:00.000Z", "recordingOccurredAt": "2026-11-20T10:00:00.000Z" }),
    ));
}

/// The URLs the profile's active vault holds, read through the host (decrypted, for an encrypted one).
fn found(tmp: &TempDir) -> Vec<String> {
    let reply = ok(one(tmp, SCOPE, json!({ "type": "search_pages" })));
    let mut urls: Vec<String> = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["url"].as_str().unwrap().to_owned())
        .collect();
    urls.sort();
    urls
}

fn active_of(tmp: &TempDir) -> Option<Config> {
    active_vault::read_config(&tmp.profile(SCOPE)).unwrap()
}

/// The completed work's manifest left behind, as a crash or a held file leaves it, then the active
/// vault `a` left for `b`: first with the manifest held open (it cannot be removed: the switch is
/// refused and `a` stays active), then again (the switch goes, the manifest with it). The old
/// discard or cancel then removes nothing, and `a` opens again with its data and key.
fn left_behind_then_switched(
    tmp: &TempDir,
    name: &str,
    saved: &[u8],
    a: &Path,
    b: &Path,
    undo: Value,
) {
    let manifest = tmp.profile(SCOPE).join(name);
    std::fs::write(&manifest, saved).unwrap();
    let keys_before = keys(tmp);
    let a_config = active_of(tmp).unwrap();
    // The host records the path as the file system resolves it (short names, case and the
    // `\\?\` prefix resolved), while `a` is built from the temporary directory as given.
    assert_eq!(
        Path::new(&a_config.active_vault),
        memocampus_native_host::mcp_publication::canonical_path(a).unwrap()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Readable by others, never removable while held (no FILE_SHARE_DELETE).
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&manifest)
            .unwrap();
        let refused_switch = open(tmp, SCOPE, b);
        assert_eq!(refused_switch["ok"], false, "{name}: {refused_switch}");
        drop(held);
        let still = active_of(tmp).unwrap();
        assert_eq!(
            still.active_vault, a_config.active_vault,
            "{name}: a stays active"
        );
        assert_eq!(still.vault_id, a_config.vault_id);
        assert!(manifest.exists());
        assert_eq!(found(tmp), ["https://kept.test/"], "{name}");
    }
    // Retried: the switch goes, and the completed manifest is gone with it.
    ok(open(tmp, SCOPE, b));
    assert!(!manifest.exists(), "{name}: forgotten before a was left");
    // The old discard or cancel removes nothing of a.
    ok(one(tmp, SCOPE, undo));
    assert!(a.exists(), "{name}: a stays");
    assert_eq!(keys(tmp), keys_before, "{name}: its key stays");
    // a opens again, with its data, decrypted with its key when it is encrypted.
    ok(open(tmp, SCOPE, a));
    assert_eq!(active_of(tmp).unwrap().vault_id, a_config.vault_id);
    assert_eq!(found(tmp), ["https://kept.test/"], "{name}");
}

#[test]
fn a_completed_creation_left_behind_never_becomes_unfinished_when_its_vault_is_left() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    common::start_recording_in(&tmp.app(), SCOPE);
    let b = tmp.0.join("b.sqlite3");
    create_plain(&tmp, SCOPE, &b);
    let a = tmp.0.join("a.sqlite3");
    let begun = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted", "path": a }),
    ));
    let saved = std::fs::read(tmp.profile(SCOPE).join("vault-create.json")).unwrap();
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_create_encrypted_commit", "recoverySpell": begun["recoverySpell"] }),
    ));
    record(&tmp, "kept");
    assert_eq!(active_of(&tmp).unwrap().mode, VaultMode::Encrypted);
    left_behind_then_switched(
        &tmp,
        "vault-create.json",
        &saved,
        &a,
        &b,
        json!({ "type": "vault_create_encrypted_cancel" }),
    );
}

#[test]
fn a_completed_restore_left_behind_never_becomes_unfinished_when_its_vault_is_left() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    common::start_recording_in(&tmp.app(), SCOPE);
    let b = tmp.0.join("b.sqlite3");
    create_plain(&tmp, SCOPE, &b);
    create_plain(&tmp, SCOPE, &tmp.0.join("source.sqlite3"));
    record(&tmp, "kept");
    let backup = backup_of(&tmp, SCOPE);
    let a = tmp.0.join("a.sqlite3");
    let restored = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore", "backupPath": backup, "path": a }),
    ));
    let saved = std::fs::read(tmp.profile(SCOPE).join("vault-restore.json")).unwrap();
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore_activate", "expectedVaultToken": restored["vaultToken"] }),
    ));
    left_behind_then_switched(
        &tmp,
        "vault-restore.json",
        &saved,
        &a,
        &b,
        json!({ "type": "vault_restore_discard" }),
    );
}

#[test]
fn a_completed_conversion_left_behind_never_becomes_unfinished_when_its_vault_is_left() {
    let tmp = TempDir::new();
    init_policy(&tmp);
    common::start_recording_in(&tmp.app(), SCOPE);
    let b = tmp.0.join("b.sqlite3");
    create_plain(&tmp, SCOPE, &b);
    create_plain(&tmp, SCOPE, &tmp.0.join("source.sqlite3"));
    record(&tmp, "kept");
    let a = tmp.0.join("a.sqlite3");
    let started = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_start", "direction": "encrypt", "expectedVaultToken": token_of(&tmp, SCOPE), "path": a }),
    ));
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_confirm", "recoverySpell": started["recoverySpell"] }),
    ));
    let saved = std::fs::read(tmp.profile(SCOPE).join("vault-convert.json")).unwrap();
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_convert_activate", "expectedVaultToken": started["vaultToken"] }),
    ));
    assert_eq!(active_of(&tmp).unwrap().mode, VaultMode::Encrypted);
    left_behind_then_switched(
        &tmp,
        "vault-convert.json",
        &saved,
        &a,
        &b,
        json!({ "type": "vault_convert_discard" }),
    );
}

#[test]
fn a_manifest_naming_the_active_path_but_not_its_file_is_never_taken_as_completed() {
    let tmp = TempDir::new();
    let b = tmp.0.join("b.sqlite3");
    create_plain(&tmp, SCOPE, &b);
    create_plain(&tmp, SCOPE, &tmp.0.join("source.sqlite3"));
    let backup = backup_of(&tmp, SCOPE);
    let a = tmp.0.join("a.sqlite3");
    let restored = ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore", "backupPath": backup, "path": a }),
    ));
    let mut saved = manifest(&tmp, SCOPE, "vault-restore.json");
    ok(one(
        &tmp,
        SCOPE,
        json!({ "type": "vault_restore_activate", "expectedVaultToken": restored["vaultToken"] }),
    ));
    // The same path and vault id, but another file than the one the restore verified.
    saved["token"] = "0".repeat(32).into();
    let path = tmp.profile(SCOPE).join("vault-restore.json");
    std::fs::write(&path, saved.to_string()).unwrap();
    ok(open(&tmp, SCOPE, &b));
    assert!(path.exists(), "not proven complete, so not forgotten");
}

// --- Concurrency: binding, promotion and discard never break the invariants ---------------------------

#[test]
fn a_discard_racing_a_selection_never_leaves_a_profile_holding_a_removed_vault() {
    for round in 0..4 {
        let tmp = TempDir::new();
        create_plain(&tmp, SCOPE, &tmp.0.join("plain.sqlite3"));
        let target = tmp.0.join("converted.sqlite3");
        let started = ok(one(
            &tmp,
            SCOPE,
            json!({ "type": "vault_convert_start", "direction": "encrypt", "expectedVaultToken": token_of(&tmp, SCOPE), "path": target }),
        ));
        ok(one(
            &tmp,
            SCOPE,
            json!({ "type": "vault_convert_confirm", "recoverySpell": started["recoverySpell"] }),
        ));
        let (discarded, selected) = std::thread::scope(|scope| {
            let discard =
                scope.spawn(|| one(&tmp, SCOPE, json!({ "type": "vault_convert_discard" })));
            let select = scope.spawn(|| open(&tmp, OTHER_SCOPE, &target));
            (discard.join().unwrap(), select.join().unwrap())
        });
        assert_eq!(discarded["ok"], true, "round {round}: {discarded}");
        // Whatever the order: a profile that holds the output still finds it, with its key.
        if let Ok(Some(config)) = active_vault::read_config(&tmp.profile(OTHER_SCOPE)) {
            assert!(
                Path::new(&config.active_vault).exists(),
                "round {round}: {selected}"
            );
            let id = serde_json::to_value(config.vault_id.unwrap()).unwrap();
            assert!(
                keys(&tmp).contains(&format!("{}.json", id.as_str().unwrap())),
                "round {round}"
            );
        } else {
            assert_eq!(selected["ok"], false, "round {round}: {selected}");
        }
    }
}
