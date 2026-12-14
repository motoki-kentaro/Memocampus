//! In its own test binary because it changes process environment variables. Those point at a
//! temporary directory, so the user's real application directory is never read.

use memocampus_native_host::active_vault::{
    self, Config, Publication, PublicationState, VaultMode,
};
use memocampus_native_host::mcp_publication::{self, Approval, Generation, InstanceId};
use memocampus_native_host::policy_store::PolicyStore;
use memocampus_visible_store::{SearchVisits, VisibleError, VisibleStore};
use rusqlite::Connection;

const INSTANCE: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

/// Issue #105, Slice 2A: the store the MCP server makes (`from_process`) reads its instance's target
/// in the process's app directory, only under that instance's approval, at the generation it was
/// made under (Round 1, F-03). The configuration of v0.1.0 (the app directory's config.json, naming
/// a published vault under a ready policy) approves nothing, and a read creates nothing.
#[test]
fn the_mcp_store_reads_its_target_only_under_its_instances_approval() {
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
    let instance = InstanceId::parse(INSTANCE).unwrap();

    // A server started with no approval is bound to no generation any approval has.
    let unbound = Generation::parse(&uuid::Uuid::new_v4().to_string()).unwrap();
    let store = VisibleStore::from_process(instance.clone(), vault.clone(), unbound).unwrap();
    let refused = |store: &VisibleStore, error: VisibleError| {
        assert_eq!(
            store.search_visits(&SearchVisits::default()).err(),
            Some(error)
        );
        assert_eq!(store.check_vault().err(), Some(error));
    };
    refused(&store, VisibleError::VaultPublicationPending);
    assert!(!dir.join("Memocampus").exists(), "a read creates nothing");

    // The configuration of v0.1.0: a published active vault and a ready policy. Not an approval.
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
    refused(&store, VisibleError::VaultPublicationPending);

    // The instance's own approval, in the process's app directory (written as the Native Host
    // leaves it; no library writes it): a store made under it reads; the one made before never.
    let approval = Approval {
        instance_id: INSTANCE.to_owned(),
        vault_path: mcp_publication::canonical_path(&vault)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        vault_token: active_vault::vault_token(&vault).unwrap(),
        mode: VaultMode::Plain,
        vault_id: None,
        generation: uuid::Uuid::new_v4().to_string(),
        approved_at: 1,
    };
    std::fs::write(
        app.join(mcp_publication::FILE_NAME),
        mcp_publication::encode(std::slice::from_ref(&approval)).unwrap(),
    )
    .unwrap();
    refused(&store, VisibleError::ApprovalSuperseded);
    let started = mcp_publication::admit(&app, &instance, &vault).unwrap();
    let store = VisibleStore::from_process(instance, vault.clone(), started.generation).unwrap();
    assert_eq!(
        store.search_visits(&SearchVisits::default()).unwrap().total,
        1
    );
    assert_eq!(
        std::fs::read(app.join("config.json")).unwrap(),
        config.to_bytes()
    );
    assert_eq!(std::fs::read(&vault).unwrap(), vault_before);
    std::fs::remove_dir_all(&dir).unwrap();
}
