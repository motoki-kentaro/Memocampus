//! In its own test binary because it changes process environment variables. Those point at a
//! temporary directory, so the user's real application directory is never read.

use memocampus_native_host::active_vault::{
    self, Config, Publication, PublicationState, VaultMode,
};
use memocampus_native_host::policy_store::PolicyStore;
use memocampus_visible_store::{SearchVisits, VisibleError, VisibleStore};
use rusqlite::Connection;

/// Issue #105, Slice 1: the store the MCP server makes reads no vault until Slice 2 decides which
/// Chrome profile's vault MCP reads. Not the app directory's config.json of earlier versions, even
/// one that names a published vault under a ready policy, and not a `--vault` path: every read is
/// refused with `mcp_target_pending`, and nothing is created.
#[test]
fn the_mcp_store_reads_no_vault_until_its_target_is_decided() {
    let dir = std::env::temp_dir().join(format!("memocampus-process-{}", uuid::Uuid::new_v4()));
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::env::remove_var("MEMOCAMPUS_APP_DIR");
    std::env::set_var("LOCALAPPDATA", &dir);

    let vault = elsewhere.join("v.sqlite3");
    Connection::open(&vault)
        .unwrap()
        .execute_batch(&format!(
            "{} INSERT INTO visits VALUES ('1', 'https://public.test/', 'P', '2026-10-01T00:00:00.000Z');",
            memocampus_native_host::schema::create_sql()
        ))
        .unwrap();
    let vault_before = std::fs::read(&vault).unwrap();

    let active = VisibleStore::from_process(None).unwrap();
    let pinned = VisibleStore::from_process(Some(vault.clone())).unwrap();
    let refused = |store: &VisibleStore| {
        assert_eq!(
            store.search_visits(&SearchVisits::default()).err(),
            Some(VisibleError::TargetPending)
        );
        assert_eq!(store.check_vault().err(), Some(VisibleError::TargetPending));
    };
    for store in [&active, &pinned] {
        refused(store);
    }
    assert!(!dir.join("Memocampus").exists(), "a read creates nothing");

    // The configuration of v0.1.0: a published active vault and a ready policy.
    let app = dir.join("Memocampus");
    std::fs::create_dir_all(&app).unwrap();
    let config = Config {
        publication: Some(Publication {
            vault_token: active_vault::vault_token(&vault).unwrap(),
            state: PublicationState::Confirmed,
            policy_revision: Some(1),
        }),
        ..Config::new(
            vault.to_string_lossy().into_owned(),
            false,
            VaultMode::Plain,
        )
    };
    std::fs::write(app.join("config.json"), config.to_bytes()).unwrap();
    PolicyStore::new(app.clone()).unwrap().initialize().unwrap();
    for store in [&active, &pinned] {
        refused(store);
    }
    assert_eq!(VisibleError::TargetPending.code(), "mcp_target_pending");
    assert_eq!(
        std::fs::read(app.join("config.json")).unwrap(),
        config.to_bytes()
    );
    assert_eq!(std::fs::read(&vault).unwrap(), vault_before);
    std::fs::remove_dir_all(&dir).unwrap();
}
