//! Issue #105, Slice 1: one host, a separate active vault per Chrome profile.

use crate::vault::{
    self, create_vault, switch_active, tests::TempDir, Active, ConfigLock, Environment, Session,
    VaultError,
};
use memocampus_native_host::active_vault::{self, Publication, PublicationState};
use rusqlite::params;

const A: &str = "5b1f6c2e-8a4d-4c1e-9f3a-2d7b6e0c9a14";
const B: &str = "c0ffee00-1234-4abc-8def-0123456789ab";

fn insert(id: &str) -> impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<usize> + '_ {
    move |db| {
        db.execute(
            "INSERT INTO visits (event_id, url, title, visited_at) VALUES (?1, 'https://a.test/', '', '2026-11-20T00:00:00.000Z')",
            params![id],
        )
    }
}

#[test]
fn without_a_profile_nothing_of_any_profile_resolves_and_nothing_is_made() {
    let tmp = TempDir::new();
    let env = Environment {
        profile_dir: None,
        ..tmp.env()
    };
    // The app directory's own config.json (v0.1.0) is there, and still never read.
    std::fs::create_dir_all(env.app_dir.as_ref().unwrap()).unwrap();
    std::fs::write(env.app_dir.as_ref().unwrap().join("config.json"), b"{}").unwrap();
    assert!(!env.management_enabled());
    assert_eq!(vault::resolve(&env), Err(VaultError::ProfileScopeRequired));
    assert_eq!(env.config_path(), Err(VaultError::ProfileScopeRequired));
    assert_eq!(
        env.default_vault_path(),
        Err(VaultError::ProfileScopeRequired)
    );
    assert!(matches!(
        ConfigLock::acquire(&env),
        Err(VaultError::ProfileScopeRequired)
    ));
    assert_eq!(
        Session::new(env.clone()).read(|_| ()),
        Err(VaultError::ProfileScopeRequired)
    );
    assert_eq!(
        VaultError::ProfileScopeRequired.code(),
        "profile_scope_required"
    );
    let names: Vec<_> = std::fs::read_dir(env.app_dir.as_ref().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("config.json")]);
}

#[test]
fn each_profile_resolves_its_own_directory_under_profiles() {
    let tmp = TempDir::new();
    let (a, b) = (tmp.profile_env(A), tmp.profile_env(B));
    let app = tmp.env().app_dir.unwrap();
    assert_eq!(
        a.config_path().unwrap(),
        app.join("profiles").join(A).join("config.json")
    );
    assert_eq!(
        b.config_path().unwrap(),
        app.join("profiles").join(B).join("config.json")
    );
    assert_eq!(
        a.default_vault_path().unwrap(),
        app.join("profiles").join(A).join("memocampus.sqlite3")
    );
    let path = tmp.0.join("a.sqlite3");
    create_vault(&path).unwrap();
    switch_active(&a, &ConfigLock::acquire(&a).unwrap(), &path, false).unwrap();
    assert!(matches!(vault::resolve(&a), Ok(Active::Configured(_))));
    assert_eq!(vault::resolve(&b), Ok(Active::NotConfigured));
}

#[test]
fn a_bound_write_lands_only_in_the_selection_it_names() {
    let tmp = TempDir::new();
    let env = tmp.profile_env(A);
    let (a, b) = (tmp.0.join("a.sqlite3"), tmp.0.join("b.sqlite3"));
    create_vault(&a).unwrap();
    create_vault(&b).unwrap();
    switch_active(&env, &ConfigLock::acquire(&env).unwrap(), &a, false).unwrap();
    let first = match vault::resolve(&env).unwrap() {
        Active::Configured(config) => config.selection_generation.unwrap(),
        other => panic!("{other:?}"),
    };
    let mut session = Session::new(env.clone());
    session.write_selected(&first, insert("1")).unwrap();
    // Another vault, then the same one again: each is a new selection.
    switch_active(&env, &ConfigLock::acquire(&env).unwrap(), &b, false).unwrap();
    assert_eq!(
        session.write_selected(&first, insert("2")),
        Err(VaultError::SelectionChanged)
    );
    switch_active(&env, &ConfigLock::acquire(&env).unwrap(), &a, false).unwrap();
    assert_eq!(
        session.write_selected(&first, insert("3")),
        Err(VaultError::SelectionChanged)
    );
    let count = |path: &std::path::Path| -> i64 {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM visits", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!((count(&a), count(&b)), (1, 0));
    assert_eq!(
        VaultError::SelectionChanged.code(),
        "vault_selection_changed"
    );
}

#[test]
fn a_new_policy_withdraws_the_approval_of_every_profile() {
    let tmp = TempDir::new();
    let (a, b) = (tmp.profile_env(A), tmp.profile_env(B));
    for (env, name) in [(&a, "a.sqlite3"), (&b, "b.sqlite3")] {
        let path = tmp.0.join(name);
        create_vault(&path).unwrap();
        switch_active(env, &ConfigLock::acquire(env).unwrap(), &path, false).unwrap();
        let mut config = match vault::resolve(env).unwrap() {
            Active::Configured(config) => config,
            other => panic!("{other:?}"),
        };
        config.publication = Some(Publication {
            vault_token: active_vault::vault_token(&path).unwrap(),
            state: PublicationState::Confirmed,
            policy_revision: Some(1),
        });
        vault::write_config(env, &config).unwrap();
    }
    vault::withdraw_all_publications(&a).unwrap();
    for env in [&a, &b] {
        match vault::resolve(env).unwrap() {
            Active::Configured(config) => {
                assert_eq!(config.publication.unwrap().state, PublicationState::Pending)
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn an_unreadable_config_of_another_profile_refuses_the_selection() {
    let tmp = TempDir::new();
    let (a, b) = (tmp.profile_env(A), tmp.profile_env(B));
    std::fs::create_dir_all(b.profile_dir().unwrap()).unwrap();
    std::fs::write(b.config_path().unwrap(), b"{ damaged").unwrap();
    let path = tmp.0.join("a.sqlite3");
    create_vault(&path).unwrap();
    assert_eq!(
        switch_active(&a, &ConfigLock::acquire(&a).unwrap(), &path, false),
        Err(VaultError::BindingUnverifiable)
    );
    assert_eq!(vault::resolve(&a), Ok(Active::NotConfigured));
    // A directory whose name is no profile scope is no profile.
    std::fs::remove_file(b.config_path().unwrap()).unwrap();
    let stray = tmp
        .env()
        .app_dir
        .unwrap()
        .join("profiles")
        .join("not-a-scope");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("config.json"), b"{ damaged").unwrap();
    switch_active(&a, &ConfigLock::acquire(&a).unwrap(), &path, false).unwrap();
}
