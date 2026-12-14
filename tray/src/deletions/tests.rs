use super::*;

pub(crate) const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
pub(crate) const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

pub(crate) struct Dir(pub PathBuf);

impl Dir {
    pub(crate) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let count = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "memocampus-tray-deletions-{}-{now}-{count}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pending(ids: &[&str]) -> Pending {
    ids.iter().map(|id| (*id).into()).collect()
}

#[test]
fn intents_round_trip_idempotently_and_only_the_requested_id_is_cleared() {
    let dir = Dir::new();
    assert_eq!(read(&dir.0), Ok(None));
    let empty = Pending::new();
    assert_eq!(add(&dir.0, A, &empty).outcome, RecordOutcome::Recorded);
    let original = fs::read(path(&dir.0)).unwrap();
    assert_eq!(add(&dir.0, A, &empty).outcome, RecordOutcome::Recorded);
    assert_eq!(fs::read(path(&dir.0)).unwrap(), original);
    assert_eq!(
        add(&dir.0, B, &pending(&[A])).outcome,
        RecordOutcome::Recorded
    );
    // No instance settings exist. Both IDs still survive a fresh read.
    assert_eq!(read(&dir.0), Ok(Some(pending(&[A, B]))));
    assert_eq!(
        clear(&dir.0, A, &pending(&[A, B])).outcome,
        RecordOutcome::Recorded
    );
    assert_eq!(read(&dir.0), Ok(Some(pending(&[B]))));
    assert_eq!(
        clear(&dir.0, B, &pending(&[B])).outcome,
        RecordOutcome::Recorded
    );
    assert_eq!(read(&dir.0), Ok(Some(empty)));
}

#[test]
fn invalid_documents_and_unreadable_entries_are_never_overwritten() {
    let dir = Dir::new();
    let invalid = [
        ("{".into(), ReadError::Format),
        (r#"{"version":2,"pending":[]}"#.into(), ReadError::Version),
        (
            r#"{"version":1,"pending":[],"extra":0}"#.into(),
            ReadError::Format,
        ),
        (
            r#"{"version":1,"version":1,"pending":[]}"#.into(),
            ReadError::Format,
        ),
        (r#"{"version":1}"#.into(), ReadError::Format),
        (r#"{"pending":[]}"#.into(), ReadError::Format),
        (r#"{"version":"1","pending":[]}"#.into(), ReadError::Format),
        (r#"{"version":1,"pending":null}"#.into(), ReadError::Format),
        (r#"{"version":1,"pending":[{}]}"#.into(), ReadError::Format),
        (
            format!(r#"{{"version":1,"pending":[{{"instance_id":"{A}","stage":0}}]}}"#),
            ReadError::Format,
        ),
        (
            format!(
                r#"{{"version":1,"pending":[{{"instance_id":"{A}"}},{{"instance_id":"{A}"}}]}}"#
            ),
            ReadError::Duplicate,
        ),
        (" ".repeat(MAX_BYTES as usize + 1), ReadError::TooLarge),
    ];
    for (text, error) in invalid {
        fs::write(path(&dir.0), &text).unwrap();
        assert_eq!(read(&dir.0), Err(error), "{error:?}");
        assert_eq!(
            add(&dir.0, B, &Pending::new()).outcome,
            RecordOutcome::Unavailable
        );
        assert_eq!(fs::read(path(&dir.0)).unwrap(), text.as_bytes());
    }
    for id in [
        A.to_ascii_uppercase(),
        A.replacen("-469f", "-569f", 1),
        "x".into(),
    ] {
        fs::write(
            path(&dir.0),
            format!(r#"{{"version":1,"pending":[{{"instance_id":"{id}"}}]}}"#),
        )
        .unwrap();
        assert_eq!(read(&dir.0), Err(ReadError::InvalidId));
        assert_eq!(
            add(&dir.0, &id, &Pending::new()).outcome,
            RecordOutcome::InvalidId
        );
    }
    fs::remove_file(path(&dir.0)).unwrap();
    fs::create_dir(path(&dir.0)).unwrap();
    assert_eq!(read(&dir.0), Err(ReadError::Io));
}

#[cfg(windows)]
#[test]
fn a_sharing_violation_is_unavailable() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = Dir::new();
    assert_eq!(
        add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let _exclusive = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path(&dir.0))
        .unwrap();
    assert_eq!(read(&dir.0), Err(ReadError::Io));
    assert_eq!(
        add(&dir.0, B, &Pending::new()).outcome,
        RecordOutcome::Unavailable
    );
}

#[test]
fn reaching_the_record_limit_preserves_all_intents_including_orphans() {
    let dir = Dir::new();
    let mut document = Document {
        version: VERSION,
        pending: (0..MAX_PENDING)
            .map(|i| Record {
                instance_id: format!("00000000-0000-4000-8000-{i:012x}"),
            })
            .collect(),
    };
    let original = serde_json::to_vec_pretty(&document).unwrap();
    fs::write(path(&dir.0), &original).unwrap();
    let existing = document.pending[0].instance_id.clone();
    assert_eq!(read(&dir.0).unwrap().unwrap().len(), MAX_PENDING);
    assert_eq!(
        add(&dir.0, &existing, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    assert_eq!(
        add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Limit
    );
    assert_eq!(fs::read(path(&dir.0)).unwrap(), original);
    document.pending.push(Record {
        instance_id: A.into(),
    });
    fs::write(path(&dir.0), serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    assert_eq!(read(&dir.0), Err(ReadError::TooMany));
}

#[test]
fn writer_contention_never_uses_a_stale_basis() {
    const CHILD_DIR: &str = "MEMOCAMPUS_TEST_DELETION_WRITER_DIR";
    const CHILD_BUSY: &str = "MEMOCAMPUS_TEST_DELETION_WRITER_BUSY";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let expected = if std::env::var_os(CHILD_BUSY).is_some() {
            RecordOutcome::Busy
        } else {
            RecordOutcome::Recorded
        };
        assert_eq!(add(Path::new(&dir), B, &Pending::new()).outcome, expected);
        return;
    }

    let dir = Dir::new();
    let competitor = |busy| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "deletions::tests::writer_contention_never_uses_a_stale_basis",
            ])
            .env(CHILD_DIR, &dir.0)
            .env_remove(CHILD_BUSY);
        if busy {
            child.env(CHILD_BUSY, "1");
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
    };
    let first = lock_writer(&dir.0).unwrap();
    let basis = read(&dir.0).unwrap();
    competitor(true);
    assert_eq!(
        save(&dir.0, basis, pending(&[A]), TempFile::place).outcome,
        RecordOutcome::Recorded
    );
    drop(first);
    competitor(false);
    assert_eq!(read(&dir.0), Ok(Some(pending(&[A, B]))));
}

#[test]
fn replace_failure_is_classified_by_readback_and_a_late_create_is_not_overwritten() {
    let dir = Dir::new();
    let failed = || io::Error::other("scripted move error");
    let next = || pending(&[A]);
    let unchanged = save(&dir.0, None, next(), |temp, _, replace| {
        assert!(!replace);
        temp.discard();
        Err(failed())
    });
    assert_eq!(unchanged.outcome, RecordOutcome::Failed);
    assert_eq!(unchanged.observed, Some(Pending::new()));
    let raced = save(&dir.0, None, next(), |temp, target, replace| {
        assert!(!replace);
        fs::write(target, b"external invalid entry").unwrap();
        temp.place(target, replace)
    });
    assert_eq!(raced.outcome, RecordOutcome::Unknown);
    assert_eq!(raced.observed, None);
    assert_eq!(fs::read(path(&dir.0)).unwrap(), b"external invalid entry");

    fs::remove_file(path(&dir.0)).unwrap();
    let visible = save(&dir.0, None, next(), |temp, target, replace| {
        temp.place(target, replace)?;
        Err(failed())
    });
    assert_eq!(read(&dir.0), Ok(Some(next())));
    assert_eq!(visible.outcome, RecordOutcome::Unknown);
    let replaced = save(
        &dir.0,
        Some(next()),
        pending(&[A, B]),
        |temp, target, replace| {
            assert!(replace);
            temp.place(target, replace)
        },
    );
    assert_eq!(replaced.outcome, RecordOutcome::Recorded);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn an_externally_removed_confirmed_intent_is_not_silently_recreated() {
    let dir = Dir::new();
    assert_eq!(
        add(&dir.0, A, &pending(&[B])).outcome,
        RecordOutcome::Unavailable
    );
    assert_eq!(read(&dir.0), Ok(None));
}
