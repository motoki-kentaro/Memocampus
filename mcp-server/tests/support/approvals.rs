//! Test support shared by the integration tests: the approvals and the instances' credentials as
//! the Native Host leaves them. The Native Host's writers live in its executable only (Round 1,
//! F-05: no library this package links can approve anything), and their own behaviour, with every
//! partial failure, is tested there (`manage::mcp_approve::store`). Here only the end states are
//! written, under the same lock and with the same credential rule, so the real server can be
//! tested against them: a grant keeps the instance's token only when it re-approves its current
//! approval's very vault; a revocation, a withdrawal and a deletion remove it.
#![allow(dead_code)]

use memocampus_native_host::active_vault::{self, VaultMode};
use memocampus_native_host::mcp_publication::{self, Approval, InstanceId, WriteHold};
use memocampus_native_host::secure_vault::secret::VaultId;
use std::fs;
use std::path::Path;

fn id(instance: &str) -> InstanceId {
    InstanceId::parse(instance).unwrap()
}

fn write(hold: &WriteHold, approvals: &[Approval]) {
    fs::write(
        hold.app_dir().join(mcp_publication::FILE_NAME),
        mcp_publication::encode(approvals).unwrap(),
    )
    .unwrap();
}

fn remove_token(app: &Path, instance: &str) {
    match fs::remove_file(id(instance).token_path(app)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => panic!("{error}"),
        _ => {}
    }
}

/// Approves `vault` for `instance` (a new generation, replacing any approval it had). The
/// generation.
pub fn approve_in(
    app: &Path,
    instance: &str,
    vault: &Path,
    mode: VaultMode,
    vault_id: Option<VaultId>,
) -> String {
    let hold = WriteHold::acquire(app).unwrap();
    let mut approvals = hold.approvals().unwrap().unwrap_or_default();
    let approval = Approval {
        instance_id: instance.to_owned(),
        vault_path: mcp_publication::canonical_path(vault)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        vault_token: active_vault::vault_token(vault).unwrap(),
        mode,
        vault_id,
        generation: uuid::Uuid::new_v4().to_string(),
        approved_at: 1,
    };
    let direct = approvals
        .iter()
        .any(|old| old.instance_id == instance && old.same_vault(&approval));
    approvals.retain(|old| old.instance_id != instance);
    if !direct {
        remove_token(app, instance);
    }
    approvals.push(approval.clone());
    write(&hold, &approvals);
    approval.generation
}

/// Approves the plain `vault` for `instance`.
pub fn approve_for(app: &Path, instance: &str, vault: &Path) -> String {
    approve_in(app, instance, vault, VaultMode::Plain, None)
}

/// Revokes the approval of `instance` and removes its token.
pub fn revoke(app: &Path, instance: &str) {
    let hold = WriteHold::acquire(app).unwrap();
    let mut approvals = hold.approvals().unwrap().unwrap_or_default();
    approvals.retain(|old| old.instance_id != instance);
    write(&hold, &approvals);
    remove_token(app, instance);
}

/// Deletes `instance`: its approval and its directory.
pub fn forget(app: &Path, instance: &str) {
    let hold = WriteHold::acquire(app).unwrap();
    let mut approvals = hold.approvals().unwrap().unwrap_or_default();
    approvals.retain(|old| old.instance_id != instance);
    write(&hold, &approvals);
    let _ = fs::remove_dir_all(id(instance).dir_in(app));
}

/// Every approval withdrawn, every instance's token removed (a policy initialization).
pub fn withdraw_all(app: &Path) {
    let hold = WriteHold::acquire(app).unwrap();
    if let Some(before) = hold.approvals().unwrap() {
        if !before.is_empty() {
            write(&hold, &[]);
        }
    }
    let root = app.join("mcp").join("instances");
    for entry in fs::read_dir(root).into_iter().flatten() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if InstanceId::parse(&name).is_some() {
            remove_token(app, &name);
        }
    }
}
