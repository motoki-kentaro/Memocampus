//! Issue #105, Slice 2C-5: requests as the tray makes them, and answers as it accepts them (or
//! not). Pure: no process is started here (`tests/admin_process.rs` runs real ones).

use super::*;
use serde_json::{json, Value};

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
const GEN: &str = "3b241101-e2bb-4255-8caf-4136c566a962";

fn request(id: u64, op: AdminOp) -> AdminRequest {
    AdminRequest {
        id,
        origin: 5,
        op,
        instance_id: A.into(),
        vault_path: op
            .names_a_vault()
            .then(|| r"C:\Vaults\personal.sqlite3".into()),
    }
}

fn finished(value: &Value, exit_code: i32) -> Exchange {
    Exchange::Finished {
        stdout: value.to_string().into_bytes(),
        exit_code,
    }
}

fn answer(request: &AdminRequest, outcome: &str, rest: Value) -> Value {
    let mut value = json!({
        "version": 1, "requestId": request.id.to_string(), "op": request.op.wire(),
        "instanceId": request.instance_id, "outcome": outcome,
    });
    for (key, field) in rest.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

#[test]
fn a_request_is_exactly_the_protocols_and_one_the_host_would_refuse_is_not_made() {
    let status = request(17, AdminOp::Status);
    let bytes = status.encode().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({ "version": 1, "requestId": "17", "op": "status", "instanceId": A,
                "vaultPath": r"C:\Vaults\personal.sqlite3" })
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&request(3, AdminOp::Withdraw).encode().unwrap()).unwrap(),
        json!({ "version": 1, "requestId": "3", "op": "revoke", "instanceId": A })
    );
    assert_eq!(AdminOp::Approve.wire(), "grant");
    assert_eq!(AdminOp::Forget.wire(), "forget");
    let with = |change: &dyn Fn(&mut AdminRequest)| {
        let mut request = request(1, AdminOp::Approve);
        change(&mut request);
        request.encode()
    };
    assert_eq!(
        with(&|r| r.instance_id = A.to_uppercase()),
        Err(RequestError::InstanceId)
    );
    assert_eq!(
        with(&|r| r.vault_path = None),
        Err(RequestError::VaultPathRequired)
    );
    assert_eq!(
        with(&|r| r.vault_path = Some("rel.sqlite3".into())),
        Err(RequestError::VaultPath)
    );
    assert_eq!(
        with(&|r| r.vault_path = Some("C:\\a\0".into())),
        Err(RequestError::VaultPath)
    );
    assert_eq!(
        with(&|r| {
            r.op = AdminOp::Forget;
        }),
        Err(RequestError::VaultPathUnexpected)
    );
    // The longest path the settings accept, in a script of 3 UTF-8 bytes per unit, fits; control
    // characters (escaped as \u00XX, 6 bytes each) beyond the limit are refused, not sent.
    let long = format!(r"C:\{}", "あ".repeat(MAX_PATH_UNITS - 3));
    assert!(with(&|r| r.vault_path = Some(long.clone())).is_ok());
    let escaped = format!(r"C:\{}", "\u{1}".repeat(MAX_PATH_UNITS - 3));
    assert_eq!(
        with(&|r| r.vault_path = Some(escaped.clone())),
        Err(RequestError::TooLarge)
    );
}

#[test]
fn a_complete_answer_about_this_request_is_taken_as_typed_results() {
    let status = request(7, AdminOp::Status);
    let cases = [
        (
            answer(
                &status,
                "ok",
                json!({ "status": { "approval": "this_target", "generation": GEN, "mode": "encrypted", "target": "present" } }),
            ),
            0,
            AdminResult::Status(StatusReport {
                approval: Relation::ThisTarget,
                generation: Some(GEN.into()),
                mode: Some(VaultMode::Encrypted),
                target: TargetState::Present,
            }),
        ),
        (
            answer(
                &status,
                "ok",
                json!({ "status": { "approval": "none", "target": "missing" } }),
            ),
            0,
            AdminResult::Status(StatusReport {
                approval: Relation::None,
                generation: None,
                mode: None,
                target: TargetState::Missing,
            }),
        ),
        (
            answer(
                &status,
                "failed",
                json!({ "error": "mcp_publications_invalid" }),
            ),
            12,
            AdminResult::Failed {
                code: "mcp_publications_invalid".into(),
                effects: None,
            },
        ),
    ];
    for (value, exit, expected) in cases {
        assert_eq!(
            classify(&status, finished(&value, exit)),
            AdminOutcome::Answered(expected),
            "{value}"
        );
    }
    let approve = request(8, AdminOp::Approve);
    assert_eq!(
        classify(
            &approve,
            finished(
                &answer(
                    &approve,
                    "ok",
                    json!({ "approval": { "generation": GEN, "mode": "plain" }, "effects": { "approval": "recorded" } })
                ),
                0
            )
        ),
        AdminOutcome::Answered(AdminResult::Approved {
            generation: GEN.into(),
            mode: VaultMode::Plain
        })
    );
    assert_eq!(
        classify(
            &approve,
            finished(
                &answer(
                    &approve,
                    "rejected",
                    json!({ "error": "vault_work_file", "effects": { "approval": "unchanged", "credentials": "untouched" } })
                ),
                11
            )
        ),
        AdminOutcome::Answered(AdminResult::Rejected {
            code: "vault_work_file".into()
        })
    );
    let failed = classify(
        &approve,
        finished(
            &answer(
                &approve,
                "failed",
                json!({ "error": "mcp_publications_unavailable", "effects": { "approval": "unchanged", "credentials": "unknown" } }),
            ),
            12,
        ),
    );
    assert_eq!(
        failed,
        AdminOutcome::Answered(AdminResult::Failed {
            code: "mcp_publications_unavailable".into(),
            effects: Some(Effects {
                approval: ApprovalEffect::Unchanged,
                credentials: Some(CredentialEffect::Unknown),
                instance_dir: None
            })
        })
    );
    assert!(
        failed.may_have_changed(AdminOp::Approve),
        "credentials unknown"
    );
    let withdraw = request(9, AdminOp::Withdraw);
    // A partial failure keeps both halves.
    assert_eq!(
        classify(
            &withdraw,
            finished(
                &answer(
                    &withdraw,
                    "partial",
                    json!({ "error": "mcp_credentials_remain", "effects": { "approval": "removed", "credentials": "remain" } })
                ),
                13
            )
        ),
        AdminOutcome::Answered(AdminResult::Partial {
            code: "mcp_credentials_remain".into(),
            effects: Effects {
                approval: ApprovalEffect::Removed,
                credentials: Some(CredentialEffect::Remain),
                instance_dir: None
            }
        })
    );
    assert_eq!(
        classify(
            &withdraw,
            finished(
                &answer(
                    &withdraw,
                    "ok",
                    json!({ "effects": { "approval": "none", "credentials": "removed" } })
                ),
                0
            )
        ),
        AdminOutcome::Answered(AdminResult::Withdrawn {
            approval: ApprovalEffect::None
        })
    );
    let forget = request(10, AdminOp::Forget);
    assert_eq!(
        classify(
            &forget,
            finished(
                &answer(
                    &forget,
                    "ok",
                    json!({ "effects": { "approval": "removed", "instanceDir": "removed" } })
                ),
                0
            )
        ),
        AdminOutcome::Answered(AdminResult::Forgotten {
            approval: ApprovalEffect::Removed
        })
    );
}

/// Round 1, S2C5-R1-03: the tray sends only requests it checked as the host does, so an `invalid`
/// answer to one is never taken as "nothing was done", however well correlated.
#[test]
fn an_invalid_answer_to_a_checked_request_is_unknown_and_may_have_changed_anything() {
    for op in [
        AdminOp::Approve,
        AdminOp::Withdraw,
        AdminOp::Forget,
        AdminOp::Status,
    ] {
        let sent = request(31, op);
        let invalid = |code: &str| answer(&sent, "invalid", json!({ "error": code }));
        let outcome = |value: &Value, exit: i32| classify(&sent, finished(value, exit));
        // Fully correlated, a valid code, the exit code of `invalid`: still not known.
        for code in [
            "request_malformed",
            "version_unsupported",
            "vault_path_invalid",
            "vault_path_required",
            "instance_id_invalid",
        ] {
            let result = outcome(&invalid(code), 10);
            assert_eq!(
                result,
                AdminOutcome::Unknown(Unknown::UnexpectedInvalid),
                "{op:?} {code}"
            );
            assert_eq!(result.may_have_changed(op), op.changes_state(), "{op:?}");
        }
        // Correlation missing or wrong: another request's answer, if any.
        let mut missing_id = invalid("request_malformed");
        missing_id["requestId"] = Value::Null;
        let mut missing_op = invalid("request_malformed");
        missing_op["op"] = Value::Null;
        let mut missing_instance = invalid("request_malformed");
        missing_instance["instanceId"] = Value::Null;
        let mut other_op = invalid("request_malformed");
        other_op["op"] = if op == AdminOp::Forget {
            "grant"
        } else {
            "forget"
        }
        .into();
        let mut other_instance = invalid("request_malformed");
        other_instance["instanceId"] = B.into();
        for value in [
            missing_id,
            missing_op,
            missing_instance,
            other_op,
            other_instance,
        ] {
            assert_eq!(
                outcome(&value, 10),
                AdminOutcome::Unknown(Unknown::Mismatch),
                "{value}"
            );
        }
        // The version, the code or the exit code wrong: unknown too.
        let mut other_version = invalid("request_malformed");
        other_version["version"] = 2.into();
        assert_eq!(
            outcome(&other_version, 10),
            AdminOutcome::Unknown(Unknown::Malformed)
        );
        assert!(matches!(
            outcome(&invalid("Not A Code"), 10),
            AdminOutcome::Unknown(_)
        ));
        assert!(matches!(
            outcome(&invalid("request_malformed"), 0),
            AdminOutcome::Unknown(_)
        ));
        assert!(matches!(
            outcome(&invalid("request_malformed"), 11),
            AdminOutcome::Unknown(_)
        ));
    }
    // The answers that are answers stay so: `rejected` alone says nothing changed.
    let approve = request(32, AdminOp::Approve);
    let rejected = classify(
        &approve,
        finished(
            &answer(
                &approve,
                "rejected",
                json!({ "error": "vault_missing", "effects": { "approval": "unchanged", "credentials": "untouched" } }),
            ),
            11,
        ),
    );
    assert!(matches!(
        rejected,
        AdminOutcome::Answered(AdminResult::Rejected { .. })
    ));
    assert!(!rejected.may_have_changed(AdminOp::Approve));
}

#[test]
fn anything_but_a_complete_correlated_answer_after_the_start_is_unknown_never_not_started() {
    let approve = request(21, AdminOp::Approve);
    let good = answer(
        &approve,
        "ok",
        json!({ "approval": { "generation": GEN, "mode": "plain" }, "effects": { "approval": "recorded" } }),
    );
    let with = |change: &dyn Fn(&mut Value)| {
        let mut value = good.clone();
        change(&mut value);
        value
    };
    let unknown = |exchange: Exchange| match classify(&approve, exchange) {
        AdminOutcome::Unknown(reason) => reason,
        other => panic!("{other:?}"),
    };
    let text = good.to_string();
    let bytes = |text: &str| Exchange::Finished {
        stdout: text.as_bytes().to_vec(),
        exit_code: 0,
    };
    // The transport's own verdicts.
    assert_eq!(unknown(Exchange::TimedOut), Unknown::TimedOut);
    assert_eq!(unknown(Exchange::Cancelled), Unknown::Cancelled);
    assert_eq!(unknown(Exchange::Overflow), Unknown::TooLarge);
    assert_eq!(unknown(Exchange::Io), Unknown::Io);
    // Cut, doubled, garbage after, empty, not UTF-8, oversized.
    assert_eq!(unknown(bytes(&text[..text.len() / 2])), Unknown::Malformed);
    assert_eq!(unknown(bytes(&format!("{text}{text}"))), Unknown::Malformed);
    assert_eq!(unknown(bytes(&format!("{text}x"))), Unknown::Malformed);
    assert_eq!(unknown(bytes("")), Unknown::Malformed);
    assert_eq!(
        unknown(Exchange::Finished {
            stdout: [text.as_bytes(), &[0xff]].concat(),
            exit_code: 0
        }),
        Unknown::Malformed
    );
    assert_eq!(
        unknown(Exchange::Finished {
            stdout: vec![b' '; MAX_RESPONSE_BYTES + 1],
            exit_code: 0
        }),
        Unknown::TooLarge
    );
    // Another request's answer: id, operation, instance.
    for changed in [
        with(&|v| v["requestId"] = "20".into()),
        with(&|v| v["requestId"] = Value::Null),
        with(&|v| v["op"] = "status".into()),
        with(&|v| v["op"] = Value::Null),
        with(&|v| v["instanceId"] = B.into()),
        with(&|v| v["instanceId"] = Value::Null),
    ] {
        assert_eq!(
            unknown(finished(&changed, 0)),
            Unknown::Mismatch,
            "{changed}"
        );
    }
    // Not exactly this protocol's answer.
    for changed in [
        with(&|v| v["version"] = 2.into()),
        with(&|v| v["extra"] = true.into()),
        with(&|v| v["vaultToken"] = "abc".into()),
        with(&|v| v["outcome"] = "done".into()),
        with(&|v| v["error"] = "x".into()),
        with(&|v| v["approval"]["generation"] = "not-a-uuid".into()),
        with(&|v| v["approval"]["mode"] = "Plain".into()),
        with(&|v| v["approval"]["token"] = "abc".into()),
        with(&|v| v["effects"]["approval"] = "removed".into()),
        with(&|v| v["status"] = json!({ "approval": "none", "target": "present" })),
        with(&|v| {
            v.as_object_mut().unwrap().remove("effects");
        }),
        with(&|v| {
            v.as_object_mut().unwrap().remove("approval");
        }),
        // A partial answer to a read-only operation, an error code that is no code.
        answer(
            &approve,
            "partial",
            json!({ "error": "x y", "effects": { "approval": "unchanged" } }),
        ),
        answer(
            &approve,
            "rejected",
            json!({ "error": "vault_missing", "effects": { "approval": "removed" } }),
        ),
        answer(&approve, "rejected", json!({ "error": "vault_missing" })),
        answer(&approve, "failed", json!({ "error": "io" })),
    ] {
        assert_eq!(
            unknown(finished(&changed, 0)),
            Unknown::Malformed,
            "{changed}"
        );
    }
    // A status that contradicts itself.
    let status = request(22, AdminOp::Status);
    for body in [
        json!({ "status": { "approval": "none", "generation": GEN, "mode": "plain", "target": "present" } }),
        json!({ "status": { "approval": "this_target", "target": "present" } }),
        json!({ "status": { "approval": "this_target", "generation": GEN, "mode": "plain", "target": "missing" } }),
    ] {
        let value = answer(&status, "ok", body);
        assert_eq!(
            classify(&status, finished(&value, 0)),
            AdminOutcome::Unknown(Unknown::Malformed),
            "{value}"
        );
    }
    let partial_status = answer(
        &status,
        "partial",
        json!({ "error": "mcp_credentials_remain", "effects": { "approval": "removed" } }),
    );
    assert_eq!(
        classify(&status, finished(&partial_status, 13)),
        AdminOutcome::Unknown(Unknown::Malformed)
    );
    // An exit code that is no answer's (a crash, a failed write of the answer, a forced end): not
    // known, whatever was written before it.
    for code in [1, 2, 14, 101, -1073741510] {
        assert_eq!(unknown(finished(&good, code)), Unknown::Crashed(code));
    }
    // An exit code that says another outcome than the answer.
    assert_eq!(unknown(finished(&good, 11)), Unknown::ExitMismatch);
    // Only these are `NotStarted`, and they come from before the start.
    for reason in [
        NotStarted::Cancelled,
        NotStarted::TimedOut,
        NotStarted::ExeMissing,
        NotStarted::LaunchFailed,
    ] {
        let outcome = classify(&approve, Exchange::NotStarted(reason));
        assert_eq!(outcome, AdminOutcome::NotStarted(reason));
        assert!(!outcome.may_have_changed(AdminOp::Approve));
    }
    assert!(AdminOutcome::Unknown(Unknown::Malformed).may_have_changed(AdminOp::Approve));
    assert!(!AdminOutcome::Unknown(Unknown::Malformed).may_have_changed(AdminOp::Status));
}

#[test]
fn the_tracker_ties_each_report_to_its_request_and_never_drops_one_whose_dialog_went() {
    let mut tracker = AdminTracker::default();
    let first = tracker
        .begin(1, AdminOp::Approve, A.into(), Some(r"C:\v.sqlite3".into()))
        .unwrap();
    // One at a time.
    assert_eq!(
        tracker.begin(1, AdminOp::Status, A.into(), Some(r"C:\v.sqlite3".into())),
        Err(BeginError::Busy)
    );
    let report = |request: &AdminRequest| AdminReport {
        request: request.clone(),
        outcome: AdminOutcome::Unknown(Unknown::TimedOut),
    };
    // Another request's report (a made-up one) is stale.
    let mut other = first.clone();
    other.id += 100;
    assert_eq!(tracker.deliver(&report(&other), Some(1)), Delivery::Stale);
    assert_eq!(tracker.pending(), Some(&first));
    // Its own report, while its dialog is still shown.
    assert_eq!(
        tracker.deliver(&report(&first), Some(1)),
        Delivery::Current(report(&first))
    );
    // The same report again (published twice): stale.
    assert_eq!(tracker.deliver(&report(&first), Some(1)), Delivery::Stale);
    // Ids are never reused.
    let second = tracker.begin(2, AdminOp::Withdraw, A.into(), None).unwrap();
    assert!(second.id > first.id);
    // Its dialog went (or another was opened): the report is still delivered, as such.
    assert_eq!(
        tracker.deliver(&report(&second), Some(3)),
        Delivery::OriginGone(report(&second))
    );
    let third = tracker.begin(3, AdminOp::Forget, A.into(), None).unwrap();
    assert_eq!(
        tracker.deliver(&report(&third), None),
        Delivery::OriginGone(report(&third))
    );
}

/// Round 1, S2C5-R1-06: ids are never reused and never wrap; when they are used up, no request is
/// made and the one in flight is kept.
#[test]
fn the_tracker_makes_no_request_once_its_ids_are_used_up() {
    let mut tracker = AdminTracker {
        last_id: u64::MAX - 1,
        pending: None,
        ..AdminTracker::default()
    };
    let last = tracker.begin(1, AdminOp::Withdraw, A.into(), None).unwrap();
    assert_eq!(last.id, u64::MAX);
    // Busy first: the request in flight is kept as it is.
    assert_eq!(
        tracker.begin(1, AdminOp::Forget, A.into(), None),
        Err(BeginError::Busy)
    );
    let report = AdminReport {
        request: last.clone(),
        outcome: AdminOutcome::Unknown(Unknown::TimedOut),
    };
    assert_eq!(
        tracker.deliver(&report, Some(1)),
        Delivery::Current(report.clone())
    );
    // Used up: no request, no id 0, again and again.
    for _ in 0..3 {
        assert_eq!(
            tracker.begin(1, AdminOp::Status, A.into(), Some(r"C:\v.sqlite3".into())),
            Err(BeginError::Exhausted)
        );
        assert_eq!(tracker.pending(), None);
        assert_eq!(tracker.last_id, u64::MAX);
    }
}

/// Round 1, S2C5-R1-01 and -04: the start's commit, deterministically.
#[test]
fn controller_end_settles_unsent_and_keeps_one_late_sent_result() {
    let mut unsent = AdminTracker::default();
    let not_sent = unsent
        .begin(4, AdminOp::Approve, A.into(), Some(r"C:\v.sqlite3".into()))
        .unwrap();
    assert_eq!(
        unsent.controller_ended(),
        Some(ControllerEnd::NotSent(not_sent.clone()))
    );
    assert_eq!(unsent.controller_ended(), None);
    assert!(!unsent.mark_sent(&not_sent));
    assert_eq!(
        unsent.begin(4, AdminOp::Status, A.into(), Some(r"C:\v.sqlite3".into())),
        Err(BeginError::ControllerEnded)
    );

    let mut sent = AdminTracker::default();
    let request = sent.begin(5, AdminOp::Withdraw, A.into(), None).unwrap();
    assert!(sent.mark_sent(&request));
    assert!(!sent.mark_sent(&request));
    assert_eq!(
        sent.controller_ended(),
        Some(ControllerEnd::Unknown(request.clone()))
    );
    assert_eq!(sent.pending(), Some(&request));
    let report = AdminReport {
        request: request.clone(),
        outcome: AdminOutcome::Unknown(Unknown::Cancelled),
    };
    assert_eq!(
        sent.deliver(&report, Some(5)),
        Delivery::Current(report.clone())
    );
    assert_eq!(sent.deliver(&report, Some(5)), Delivery::Stale);
    assert!(sent.has_controller_ended());
    assert_eq!(
        sent.begin(5, AdminOp::Withdraw, A.into(), None),
        Err(BeginError::ControllerEnded)
    );
}

#[test]
fn late_result_after_controller_end_keeps_origin_correlation() {
    let mut tracker = AdminTracker::default();
    let request = tracker.begin(8, AdminOp::Forget, A.into(), None).unwrap();
    let other = tracker.begin(8, AdminOp::Status, A.into(), Some(r"C:\v.sqlite3".into()));
    assert_eq!(other, Err(BeginError::Busy));
    assert!(tracker.mark_sent(&request));
    assert_eq!(
        tracker.controller_ended(),
        Some(ControllerEnd::Unknown(request.clone()))
    );
    let report = AdminReport {
        request,
        outcome: AdminOutcome::Answered(AdminResult::Forgotten {
            approval: ApprovalEffect::Removed,
        }),
    };
    assert_eq!(
        tracker.deliver(&report, None),
        Delivery::OriginGone(report.clone())
    );
    assert_eq!(tracker.deliver(&report, Some(8)), Delivery::Stale);
    assert_eq!(tracker.controller_ended(), None);
}

#[test]
fn an_unsent_request_is_freed_without_reusing_its_id_or_accepting_a_late_report() {
    let mut tracker = AdminTracker::default();
    let first = tracker
        .begin(1, AdminOp::Approve, A.into(), Some(r"C:\v.sqlite3".into()))
        .unwrap();
    assert!(tracker.reject_unsent(&first));
    assert!(!tracker.reject_unsent(&first));
    let second = tracker.begin(1, AdminOp::Withdraw, A.into(), None).unwrap();
    assert_eq!(second.id, first.id + 1);
    assert_eq!(
        tracker.deliver(
            &AdminReport {
                request: first,
                outcome: AdminOutcome::Unknown(Unknown::TimedOut),
            },
            Some(1)
        ),
        Delivery::Stale
    );
    assert_eq!(tracker.pending(), Some(&second));
}

/// Round 1, S2C5-R1-01 and -04: the start's commit, deterministically.
#[test]
fn the_cancel_and_the_start_are_ordered_by_one_mutex_and_the_cancel_wins_over_the_deadline() {
    use std::time::{Duration, Instant};
    let later = Instant::now() + Duration::from_secs(60);
    // The cancel first: `resume` is never called.
    let cancel = CancelToken::default();
    cancel.cancel();
    let mut resumed = false;
    assert_eq!(
        cancel.commit_start(later, || {
            resumed = true;
            true
        }),
        StartCommit::Cancelled
    );
    assert!(!resumed);
    // The deadline passed: not called either; with a cancel too, the cancel is what is reported.
    let fresh = CancelToken::default();
    let past = Instant::now();
    assert_eq!(
        fresh.commit_start(past, || {
            resumed = true;
            true
        }),
        StartCommit::TimedOut
    );
    assert!(!resumed);
    assert_eq!(
        cancel.commit_start(past, || unreachable!()),
        StartCommit::Cancelled
    );
    // A failed resume and a successful one.
    assert_eq!(fresh.commit_start(later, || false), StartCommit::Failed);
    assert_eq!(fresh.commit_start(later, || true), StartCommit::Started);
    // A cancel that comes while the start is being committed waits for it, then holds: the start
    // was first.
    let token = CancelToken::default();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (go_tx, go) = std::sync::mpsc::channel::<()>();
    let committing = {
        let token = token.clone();
        std::thread::spawn(move || {
            token.commit_start(later, || {
                entered_tx.send(()).unwrap();
                go.recv().unwrap();
                true
            })
        })
    };
    entered.recv().unwrap();
    let canceller = {
        let token = token.clone();
        std::thread::spawn(move || token.cancel())
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(!canceller.is_finished(), "the cancel waits for the commit");
    go_tx.send(()).unwrap();
    assert_eq!(committing.join().unwrap(), StartCommit::Started);
    canceller.join().unwrap();
    assert!(token.is_cancelled());
    assert_eq!(
        token.commit_start(later, || unreachable!()),
        StartCommit::Cancelled
    );
    // A poisoned mutex (a resume that panicked) never lets another start through.
    let poisoned = CancelToken::default();
    let inner = poisoned.clone();
    let _ =
        std::thread::spawn(move || inner.commit_start(later, || panic!("resume panicked"))).join();
    assert!(poisoned.is_cancelled());
    assert_eq!(
        poisoned.commit_start(later, || unreachable!()),
        StartCommit::Cancelled
    );
    poisoned.cancel();
}
