//! The writers of the MCP approvals and of the instances' credentials (Round 1, F-01, F-02, F-07):
//! what each one does to the file and to the tokens, alone, together, and when part of it fails.
//! The verification is `grant`'s (its own tests); these give `record` targets directly.

use super::*;
use memocampus_native_host::mcp_publication::{
    admit, admit_pinned, read, GateError, ReadHold, FILE_NAME, MAX_BYTES,
};
use std::path::PathBuf;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("memocampus-mcpstore-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn app(&self) -> PathBuf {
        self.0.join("app")
    }

    fn vault(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, name).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

fn id(text: &str) -> InstanceId {
    InstanceId::parse(text).unwrap()
}

fn target(instance: &str, vault: &Path) -> VerifiedTarget {
    VerifiedTarget {
        instance: id(instance),
        vault_path: mcp_publication::canonical_path(vault).unwrap(),
        vault_token: memocampus_native_host::active_vault::vault_token(vault).unwrap(),
        mode: memocampus_native_host::active_vault::VaultMode::Plain,
        vault_id: None,
    }
}

/// The token a start of `instance` would have made (its content does not matter here).
fn issue_token(app: &Path, instance: &str, text: &str) -> PathBuf {
    let token = id(instance).token_path(app);
    fs::create_dir_all(token.parent().unwrap()).unwrap();
    fs::write(&token, text).unwrap();
    token
}

fn file(app: &Path) -> Option<Vec<u8>> {
    fs::read(app.join(FILE_NAME)).ok()
}

#[test]
fn every_grant_is_a_new_generation_and_none_comes_back() {
    let dir = Dir::new();
    let app = dir.app();
    let (a, b) = (dir.vault("a.sqlite3"), dir.vault("b.sqlite3"));
    let first = record(&app, target(A, &a)).unwrap();
    let started = admit(&app, &id(A), &a).unwrap();
    assert_eq!(started.generation.as_str(), first.generation);
    // Revoked, then approved again for the same vault: another generation; the server started
    // under the first is superseded for ever.
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    let second = record(&app, target(A, &a)).unwrap();
    assert_ne!(second.generation, first.generation);
    assert_eq!(
        admit_pinned(&app, &id(A), &a, &started.generation),
        Err(GateError::Superseded)
    );
    // A → B → A: each a new approval; the first never again.
    let to_b = record(&app, target(A, &b)).unwrap();
    assert_eq!(admit(&app, &id(A), &a), Err(GateError::NotApproved));
    let back = record(&app, target(A, &a)).unwrap();
    assert!(![&first, &second, &to_b]
        .iter()
        .any(|old| old.generation == back.generation));
    assert_eq!(
        admit_pinned(&app, &id(A), &a, &started.generation),
        Err(GateError::Superseded)
    );
    // Deleted and made again under the same id: nothing until a new approval.
    assert_eq!(forget_instance(&app, &id(A)), Ok(true));
    assert_eq!(admit(&app, &id(A), &a), Err(GateError::NotApproved));
    let renewed = record(&app, target(A, &a)).unwrap();
    assert_eq!(
        admit_pinned(&app, &id(A), &a, &started.generation),
        Err(GateError::Superseded)
    );
    assert_eq!(
        admit(&app, &id(A), &a).unwrap().generation.as_str(),
        renewed.generation
    );
}

#[test]
fn a_credential_stays_only_with_a_direct_reapproval_of_the_very_same_vault() {
    let dir = Dir::new();
    let app = dir.app();
    let (x, y) = (dir.vault("x.sqlite3"), dir.vault("y.sqlite3"));
    // Direct re-approval of the current approval's vault: kept (the generation changes).
    record(&app, target(A, &x)).unwrap();
    let token = issue_token(&app, A, "x-token");
    record(&app, target(A, &x)).unwrap();
    assert_eq!(fs::read_to_string(&token).unwrap(), "x-token");
    // Another vault: removed before the approval is written.
    record(&app, target(A, &y)).unwrap();
    assert!(!token.exists());
    // X approved, token issued, revoked, Y approved: the old token is gone with the revocation.
    record(&app, target(A, &x)).unwrap();
    issue_token(&app, A, "x-token");
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    assert!(!token.exists());
    record(&app, target(A, &y)).unwrap();
    assert!(!token.exists());
    // Revoked, then the same vault approved again: not a direct re-approval; a new token is made by
    // the next start.
    issue_token(&app, A, "y-token");
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    record(&app, target(A, &y)).unwrap();
    assert!(!token.exists());
    // A token with no approval at all (left by a crash or a failed removal): never inherited.
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    issue_token(&app, A, "residual");
    record(&app, target(A, &x)).unwrap();
    assert!(!token.exists(), "a residual token never carries over");
    // A file whose content (identity) changed at the same path is another vault: removed.
    issue_token(&app, A, "x-token");
    let aside = dir.0.join("aside.sqlite3");
    fs::rename(&x, &aside).unwrap();
    fs::copy(&aside, &x).unwrap();
    record(&app, target(A, &x)).unwrap();
    assert!(!token.exists());
    // A token being written when a start crashed is a credential too.
    let temp = id(A).dir_in(&app).join("http-token.0123.tmp");
    fs::write(&temp, "partial").unwrap();
    let unrelated = id(A).dir_in(&app).join("notes.txt");
    fs::write(&unrelated, "kept").unwrap();
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    assert!(!temp.exists());
    assert!(unrelated.exists(), "only credential files are removed");
    // Revoking what is not approved removes a residual token too, and creates no file.
    issue_token(&app, B, "b-token");
    assert_eq!(revoke(&app, &id(B)), Ok(false));
    assert!(!id(B).token_path(&app).exists());
    // Forgetting the instance removes its directory.
    issue_token(&app, A, "x-token");
    record(&app, target(A, &x)).unwrap();
    assert_eq!(forget_instance(&app, &id(A)), Ok(true));
    assert!(!id(A).dir_in(&app).exists());
}

/// Re-review Round 2, NEW-2: a credential is named as Windows resolves names, ASCII case ignored;
/// nothing else in the directory is one.
#[test]
fn a_credential_is_known_in_any_ascii_case_and_nothing_else_is_one() {
    for name in [
        "http-token",
        "HTTP-TOKEN",
        "Http-Token",
        "http-token.0123.tmp",
        "HTTP-TOKEN.0123.TMP",
        "Http-Token.ab.Tmp",
    ] {
        assert!(is_credential(name), "{name}");
    }
    for name in [
        "http-token.tmp",
        "http-token.",
        "http-token.0123",
        "http-token.0123.tmp.bak",
        "http-tokens",
        "xhttp-token",
        "notes.txt",
        "http-tokén.0.tmp",
        "",
    ] {
        assert!(!is_credential(name), "{name}");
    }
    // An old token named in capitals is not carried to another vault, and is revoked with the
    // approval; an unrelated file stays.
    let dir = Dir::new();
    let app = dir.app();
    let (x, y) = (dir.vault("x.sqlite3"), dir.vault("y.sqlite3"));
    let instance = id(A).dir_in(&app);
    let names = |dir: &Path| -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    record(&app, target(A, &x)).unwrap();
    fs::create_dir_all(&instance).unwrap();
    fs::write(instance.join("HTTP-TOKEN"), "x-token").unwrap();
    fs::write(instance.join("Http-Token.77.TMP"), "partial").unwrap();
    fs::write(instance.join("notes.txt"), "kept").unwrap();
    record(&app, target(A, &y)).unwrap();
    assert_eq!(names(&instance), ["notes.txt"]);
    fs::write(instance.join("HTTP-TOKEN"), "y-token").unwrap();
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    assert_eq!(names(&instance), ["notes.txt"]);
}

#[test]
fn a_withdrawal_of_every_approval_takes_every_token_and_none_reaches_another_vault() {
    let dir = Dir::new();
    let app = dir.app();
    assert_eq!(withdraw_all(&app), Ok(0));
    assert!(file(&app).is_none(), "nothing created");
    let (x, y) = (dir.vault("x.sqlite3"), dir.vault("y.sqlite3"));
    record(&app, target(A, &x)).unwrap();
    record(&app, target(B, &x)).unwrap();
    let tokens = [issue_token(&app, A, "a"), issue_token(&app, B, "b")];
    // Not an instance's directory: never touched.
    let stray = app.join("mcp").join("instances").join("not-an-id");
    fs::create_dir_all(&stray).unwrap();
    fs::write(stray.join("http-token"), "stray").unwrap();
    assert_eq!(withdraw_all(&app), Ok(2));
    assert!(tokens.iter().all(|token| !token.exists()));
    assert!(stray.join("http-token").exists());
    assert_eq!(admit(&app, &id(A), &x), Err(GateError::NotApproved));
    // Another vault approved afterwards: a new token by its next start, never the old one.
    record(&app, target(A, &y)).unwrap();
    assert!(!tokens[0].exists());
    assert_eq!(withdraw_all(&app), Ok(1));
    assert_eq!(
        withdraw_all(&app),
        Ok(0),
        "again: nothing left, nothing revived"
    );
    assert_eq!(read(&app).unwrap(), Vec::new());
}

#[test]
fn a_damaged_file_is_never_replaced_but_a_revocation_still_removes_the_credentials() {
    let dir = Dir::new();
    let app = dir.app();
    let x = dir.vault("x.sqlite3");
    record(&app, target(A, &x)).unwrap();
    let token = issue_token(&app, A, "x-token");
    for text in ["", "{", "{\"version\":2,\"approvals\":[]}"] {
        fs::write(app.join(FILE_NAME), text).unwrap();
        assert_eq!(
            record(&app, target(B, &x)).unwrap_err(),
            PublicationError::Invalid
        );
        issue_token(&app, A, "x-token");
        assert_eq!(
            revoke(&app, &id(A)),
            Err(RevokeError::Approvals {
                error: PublicationError::Invalid,
                credentials_removed: true
            })
        );
        assert!(!token.exists(), "the safe side: the credential is gone");
        assert!(matches!(
            withdraw_all(&app),
            Err(RevokeError::Approvals {
                error: PublicationError::Invalid,
                ..
            })
        ));
        assert!(matches!(
            forget_instance(&app, &id(A)),
            Err(RevokeError::Approvals {
                error: PublicationError::Invalid,
                ..
            })
        ));
        assert_eq!(fs::read_to_string(app.join(FILE_NAME)).unwrap(), text);
    }
}

#[test]
fn a_grant_that_fails_halfway_leaves_no_credential_for_the_new_vault() {
    let dir = Dir::new();
    let app = dir.app();
    let (x, y) = (dir.vault("x.sqlite3"), dir.vault("y.sqlite3"));
    let approved = record(&app, target(A, &x)).unwrap();
    let before = file(&app);
    // The token cannot be removed (a directory in its place): nothing is approved, the file stays.
    let token = id(A).token_path(&app);
    fs::create_dir_all(&token).unwrap();
    assert_eq!(
        record(&app, target(A, &y)).unwrap_err(),
        PublicationError::Io
    );
    assert_eq!(file(&app), before);
    assert_eq!(admit(&app, &id(A), &y), Err(GateError::NotApproved));
    fs::remove_dir(&token).unwrap();
    // The token is removed but the file cannot be written (or the process ends there): the old
    // approval stays, without its token; Y is not approved and no credential reaches it.
    issue_token(&app, A, "x-token");
    FAIL_NEXT_WRITE.with(|fail| fail.set(true));
    assert_eq!(
        record(&app, target(A, &y)).unwrap_err(),
        PublicationError::Io
    );
    assert!(!token.exists());
    assert_eq!(file(&app), before);
    assert_eq!(
        admit(&app, &id(A), &x).unwrap().generation.as_str(),
        approved.generation
    );
    assert_eq!(admit(&app, &id(A), &y), Err(GateError::NotApproved));
    // Retried: done.
    record(&app, target(A, &y)).unwrap();
    assert!(admit(&app, &id(A), &y).is_ok());
}

#[test]
fn a_revocation_that_fails_halfway_says_which_half_and_is_done_by_a_retry() {
    let dir = Dir::new();
    let app = dir.app();
    let (x, y) = (dir.vault("x.sqlite3"), dir.vault("y.sqlite3"));
    record(&app, target(A, &x)).unwrap();
    let token = issue_token(&app, A, "x-token");
    // The file cannot be written: not revoked (said so), the credential removed anyway.
    FAIL_NEXT_WRITE.with(|fail| fail.set(true));
    assert_eq!(
        revoke(&app, &id(A)),
        Err(RevokeError::Approvals {
            error: PublicationError::Io,
            credentials_removed: true
        })
    );
    assert!(admit(&app, &id(A), &x).is_ok());
    assert!(!token.exists());
    assert_eq!(revoke(&app, &id(A)), Ok(true));
    // Revoked, but the credential cannot be removed: said so; it reads nothing, and Y is never
    // approved while it is there.
    record(&app, target(A, &x)).unwrap();
    fs::create_dir_all(&token).unwrap();
    fs::write(token.join("blocker"), "").unwrap();
    assert_eq!(revoke(&app, &id(A)), Err(RevokeError::Credentials));
    assert_eq!(RevokeError::Credentials.code(), "mcp_credentials_remain");
    assert_eq!(admit(&app, &id(A), &x), Err(GateError::NotApproved));
    assert_eq!(
        record(&app, target(A, &y)).unwrap_err(),
        PublicationError::Io
    );
    assert_eq!(admit(&app, &id(A), &y), Err(GateError::NotApproved));
    fs::remove_dir_all(&token).unwrap();
    issue_token(&app, A, "x-token");
    assert_eq!(
        revoke(&app, &id(A)),
        Ok(false),
        "the retry removes what was left"
    );
    assert!(!token.exists());
    // A withdrawal of every approval likewise.
    record(&app, target(A, &x)).unwrap();
    record(&app, target(B, &x)).unwrap();
    issue_token(&app, B, "b-token");
    fs::create_dir_all(&token).unwrap();
    fs::write(token.join("blocker"), "").unwrap();
    assert_eq!(withdraw_all(&app), Err(RevokeError::Credentials));
    assert!(read(&app).unwrap().is_empty(), "every approval is gone");
    assert!(!id(B).token_path(&app).exists(), "the others' tokens too");
    fs::remove_dir_all(&token).unwrap();
    issue_token(&app, A, "x-token");
    assert_eq!(withdraw_all(&app), Ok(0));
    assert!(!token.exists());
}

#[test]
fn writers_of_different_instances_never_lose_each_other() {
    let dir = Dir::new();
    let app = dir.app();
    let vaults: Vec<PathBuf> = (0..8)
        .map(|n| dir.vault(&format!("v{n}.sqlite3")))
        .collect();
    let ids: Vec<String> = (0..8).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    std::thread::scope(|scope| {
        for (instance, vault) in ids.iter().zip(&vaults) {
            let app = &app;
            scope.spawn(move || {
                record(app, target(instance, vault)).unwrap();
            });
        }
    });
    for (instance, vault) in ids.iter().zip(&vaults) {
        assert!(admit(&app, &id(instance), vault).is_ok(), "{instance}");
    }
    std::thread::scope(|scope| {
        for instance in &ids[..4] {
            let app = &app;
            scope.spawn(move || assert_eq!(revoke(app, &id(instance)), Ok(true)));
        }
        for (instance, vault) in ids[4..].iter().zip(&vaults[4..]) {
            let app = &app;
            scope.spawn(move || {
                record(app, target(instance, vault)).unwrap();
            });
        }
    });
    let left: Vec<String> = read(&app)
        .unwrap()
        .into_iter()
        .map(|a| a.instance_id)
        .collect();
    assert_eq!(left.len(), 4);
    for instance in &ids[4..] {
        assert!(left.contains(instance));
    }
}

#[test]
fn an_approval_that_would_not_fit_is_refused_and_the_file_kept() {
    let dir = Dir::new();
    let app = dir.app();
    let x = dir.vault("x.sqlite3");
    // Approvals with long (valid) paths, until the file is just under the bound.
    let long = dir.0.join(format!("{}.sqlite3", "l".repeat(200)));
    fs::write(&long, "long").unwrap();
    let mut approvals = Vec::new();
    loop {
        let mut next = approvals.clone();
        next.push(Approval {
            instance_id: uuid::Uuid::new_v4().to_string(),
            vault_path: format!(r"{}\{}", long.display(), "p".repeat(4000)),
            vault_token: memocampus_native_host::active_vault::vault_token(&long).unwrap(),
            mode: memocampus_native_host::active_vault::VaultMode::Plain,
            vault_id: None,
            generation: uuid::Uuid::new_v4().to_string(),
            approved_at: 1,
        });
        if mcp_publication::encode(&next).map_or(true, |bytes| bytes.len() as u64 > MAX_BYTES - 600)
        {
            break;
        }
        approvals = next;
    }
    // Exactly 600 bytes left: room for one ordinary approval, not for a long one.
    let short = MAX_BYTES as usize - 600 - mcp_publication::encode(&approvals).unwrap().len();
    approvals
        .last_mut()
        .unwrap()
        .vault_path
        .push_str(&"p".repeat(short));
    assert_eq!(
        mcp_publication::encode(&approvals).unwrap().len() as u64,
        MAX_BYTES - 600
    );
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join(FILE_NAME),
        mcp_publication::encode(&approvals).unwrap(),
    )
    .unwrap();
    let before = file(&app);
    let mut big = target(A, &x);
    big.vault_path = PathBuf::from(format!(r"{}\{}", dir.0.display(), "q".repeat(1000)));
    assert_eq!(record(&app, big).unwrap_err(), PublicationError::TooLarge);
    assert_eq!(file(&app), before, "the valid file is kept as it was");
    assert_eq!(PublicationError::TooLarge.code(), "mcp_publications_full");
    // What fits is still approved.
    assert!(record(&app, target(A, &x)).is_ok());
}

#[test]
fn a_start_holding_the_lock_finishes_before_any_writer_and_never_after_one() {
    let dir = Dir::new();
    let app = dir.app();
    let x = dir.vault("x.sqlite3");
    record(&app, target(A, &x)).unwrap();
    // A start holds the lock shared: it checks its approval and makes its token. A revocation
    // waits for it, then removes the token it made.
    let hold = ReadHold::acquire(&app).unwrap();
    let admitted = hold.admit(&id(A), &x).unwrap();
    // Deterministic: every writer begins by taking this lock exclusively, which it cannot now.
    let probe = fs::File::open(app.join(mcp_publication::LOCK_NAME)).unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    std::thread::scope(|scope| {
        let revoking = scope.spawn(|| revoke(&app, &id(A)));
        let token = issue_token(&app, A, "made under the hold");
        assert!(
            !revoking.is_finished(),
            "no writer while a start holds the lock"
        );
        assert_eq!(hold.confirm(&id(A), &x, &admitted), Ok(()));
        drop(hold);
        assert_eq!(revoking.join().unwrap(), Ok(true));
        assert!(!token.exists());
    });
    // A start after the deletion of its instance finds nothing and makes nothing.
    record(&app, target(A, &x)).unwrap();
    issue_token(&app, A, "t");
    assert_eq!(forget_instance(&app, &id(A)), Ok(true));
    let hold = ReadHold::acquire(&app).unwrap();
    assert_eq!(hold.admit(&id(A), &x), Err(GateError::NotApproved));
    assert!(!id(A).dir_in(&app).exists());
}
