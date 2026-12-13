use super::*;
use crate::settings::Instance;
use crate::state::{LastExit, Snapshot};
use std::path::PathBuf;

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

fn instance(id: &str, name: &str, port: u16) -> Instance {
    Instance {
        id: id.into(),
        name: name.into(),
        description: None,
        vault_path: format!(r"C:\Vaults\{name}.sqlite3"),
        listen_port: port,
        allow_hosts: Vec::new(),
        server_autostart: true,
    }
}

fn status(id: &str, name: &str, port: u16, state: ServerState) -> Status {
    let mut snapshot = Snapshot::initial();
    if state == ServerState::Running {
        snapshot.port = Some(port);
        snapshot.pid = Some(4242);
    }
    if let ServerState::Error(ErrorKind::VaultRefused(code)) = &state {
        snapshot.vault = VaultStatus::Refused(code.clone());
    }
    // A running server here was started with the saved settings (and its report names that start).
    let applied = match state {
        ServerState::Running => AppliedSettings::Confirmed(instance(id, name, port)),
        ServerState::Starting | ServerState::Stopping => AppliedSettings::Unconfirmed,
        _ => AppliedSettings::NotRunning,
    };
    snapshot.state = state;
    Status {
        id: id.into(),
        saved: instance(id, name, port),
        snapshot,
        hold: None,
        deletion_block: None,
        regeneration: None,
        applied,
        restart_needed: false,
        hosts_changed: false,
        previous: Previous::Ended,
        incarnation: 1,
    }
}

fn inputs(instances: Vec<Status>) -> Inputs {
    Inputs {
        instances,
        settings_note: SettingsNote::InForce,
        deletions_unavailable: false,
        autostart_setting: true,
        autostart: Autostart::Registered(Approval::Enabled),
        last_error: None,
        copy_failed: false,
        quitting: false,
        dialog: DialogShown::None,
        app_dir: PathBuf::from(r"C:\Users\x\AppData\Local\Memocampus"),
    }
}

#[test]
fn deletion_status_is_localized_separately_from_liveness_and_stop_remains_available() {
    let mut data = inputs(vec![
        status(A, "Personal", 8765, ServerState::Running),
        status(B, "Work", 8766, ServerState::Stopped),
    ]);
    for lang in [Lang::Ja, Lang::En] {
        data.instances[0].deletion_block = Some(DeletionBlock::Pending);
        data.instances[1].deletion_block = None;
        data.deletions_unavailable = false;
        let current = view(&data, lang);
        assert_eq!(current.instances[0].note, t(lang, Key::DeletionPending));
        assert_eq!(current.icon, IconKind::Running);
        assert!(!current.instances[0].restart && current.instances[0].stop);
        assert!(current.start_all && current.instances[1].start);
        data.deletions_unavailable = true;
        for status in &mut data.instances {
            status.deletion_block = Some(DeletionBlock::Unavailable);
        }
        let current = view(&data, lang);
        assert!(current
            .settings_note
            .contains(&t(lang, Key::DeletionUnavailable)));
        assert_eq!(
            current.instances[0].status,
            fill(
                lang,
                Key::StatusLine,
                &[("state", &t(lang, Key::StateRunning))]
            )
        );
        assert_eq!(current.instances[0].note, t(lang, Key::DeletionUnavailable));
        assert!(!current.start_all && !current.instances[1].start);
        assert!(!current.instances[0].restart && current.stop_all && current.quit);
    }
}

/// Slice 2C-2: from the request on until the dialog is destroyed, every tray operation is shown
/// disabled, Quit and the copies included; the dialog's own item only brings a shown dialog to the
/// front, and says that it is shown.
#[test]
fn while_the_settings_dialog_is_asked_for_shown_or_closing_no_tray_operation_is_offered() {
    let base = || {
        let mut i = inputs(vec![
            status(A, "Personal", 8765, ServerState::Running),
            status(B, "Work", 8766, ServerState::Stopped),
        ]);
        i.autostart = Autostart::PathMismatch(Approval::Enabled);
        i
    };
    let free = ja(&base());
    assert!(free.start_all && free.stop_all && free.quit && free.repair_enabled);
    assert!(free.settings_dialog);
    assert_eq!(
        free.settings_dialog_label,
        t(Lang::Ja, Key::SettingsDialogMenu)
    );
    for shown in [DialogShown::Pending, DialogShown::Open] {
        let mut i = base();
        i.dialog = shown;
        for v in [ja(&i), view(&i, Lang::En)] {
            assert!(
                !(v.start_all
                    || v.stop_all
                    || v.autostart_enabled
                    || v.repair_enabled
                    || v.open_settings
                    || v.reload
                    || v.open_logs
                    || v.quit),
                "{shown:?}: {v:?}"
            );
            for instance in &v.instances {
                assert!(
                    !(instance.start || instance.stop || instance.restart || instance.copy),
                    "{shown:?}: {instance:?}"
                );
            }
            assert_eq!(v.settings_dialog, shown == DialogShown::Open, "{shown:?}");
        }
        assert_eq!(
            view(&i, Lang::En).settings_dialog_label,
            t(Lang::En, Key::SettingsDialogShown)
        );
        assert_eq!(
            ja(&i).settings_dialog_label,
            t(Lang::Ja, Key::SettingsDialogShown)
        );
    }
    // Quitting: not even the dialog's item.
    let mut i = base();
    i.quitting = true;
    assert!(!ja(&i).settings_dialog);
}

fn one(state: ServerState) -> Inputs {
    inputs(vec![status(A, "Personal", 8765, state)])
}

fn ja(i: &Inputs) -> View {
    view(i, Lang::Ja)
}

fn ops(state: ServerState) -> (bool, bool, bool) {
    let v = ja(&one(state));
    (
        v.instances[0].start,
        v.instances[0].stop,
        v.instances[0].restart,
    )
}

const ALL_STATES: [fn() -> ServerState; 18] = [
    || ServerState::Stopped,
    || ServerState::Starting,
    || ServerState::Running,
    || ServerState::Stopping,
    || ServerState::Error(ErrorKind::SettingsInvalid("settings_invalid_json".into())),
    || ServerState::Error(ErrorKind::McpMissing),
    || ServerState::Error(ErrorKind::LaunchFailed),
    || ServerState::Error(ErrorKind::PortInUse),
    || ServerState::Error(ErrorKind::ListenFailed("os_10013".into())),
    || ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into())),
    || ServerState::Error(ErrorKind::StartRefused(Some("token".into()))),
    || ServerState::Error(ErrorKind::StartRefused(None)),
    || ServerState::Error(ErrorKind::StartTimeout),
    || {
        ServerState::Error(ErrorKind::Crashed {
            exit: Some(1),
            will_restart: true,
        })
    },
    || {
        ServerState::Error(ErrorKind::Crashed {
            exit: None,
            will_restart: false,
        })
    },
    || ServerState::Error(ErrorKind::CrashLoop),
    || ServerState::Error(ErrorKind::Held("instance_target_changed".into())),
    || ServerState::Error(ErrorKind::PreviousNotEnded),
];

#[test]
fn each_state_allows_exactly_the_operations_that_make_sense() {
    // (start, stop, restart)
    assert_eq!(ops(ServerState::Stopped), (true, false, false));
    assert_eq!(ops(ServerState::Starting), (false, true, false));
    assert_eq!(ops(ServerState::Running), (false, true, true));
    assert_eq!(ops(ServerState::Stopping), (false, false, false));
    // An error is started again (retried), never "restarted": a restart is for a server that runs
    // (review round 1, F-09 12.3).
    let error = ServerState::Error(ErrorKind::PortInUse);
    assert_eq!(ops(error), (true, false, false), "an error can be retried");
    // A restart pending after a crash can be cancelled by Stop (F-09 12.2).
    let pending = ServerState::Error(ErrorKind::Crashed {
        exit: Some(101),
        will_restart: true,
    });
    assert_eq!(ops(pending), (true, true, false));
    let given_up = ServerState::Error(ErrorKind::CrashLoop);
    assert_eq!(ops(given_up), (true, false, false));
}

#[test]
fn a_held_instance_can_be_stopped_but_never_started_or_restarted() {
    for state in ALL_STATES {
        let mut i = one(state());
        i.instances[0].hold = Some(Hold::TargetChanged);
        let v = ja(&i);
        let item = &v.instances[0];
        assert!(
            !item.start && !item.restart,
            "{:?}",
            i.instances[0].snapshot.state
        );
        assert_eq!(
            item.stop,
            matches!(
                i.instances[0].snapshot.state,
                ServerState::Running
                    | ServerState::Starting
                    | ServerState::Error(ErrorKind::Crashed {
                        will_restart: true,
                        ..
                    })
            )
        );
        assert!(item.note.contains("承認管理") && item.note.contains("失効していません"));
        assert!(!v.start_all || i.instances.len() > 1);
        // Removed: nothing at all but copying.
        i.instances[0].hold = Some(Hold::Removed);
        let item = ja(&i).instances[0].clone();
        assert!(!item.start && !item.stop && !item.restart && item.copy);
        assert!(item.note.contains("撤回されていません"));
    }
}

#[test]
fn an_unusable_settings_file_allows_no_start_and_says_why() {
    let mut i = one(ServerState::Running);
    i.settings_note = SettingsNote::Invalid {
        code: "settings_invalid_duplicate_port".into(),
        kept: true,
    };
    let v = ja(&i);
    assert!(!v.instances[0].restart && v.instances[0].stop);
    assert!(!v.start_all && v.stop_all);
    assert_eq!(v.icon, IconKind::Error);
    assert!(v.settings_note.contains("不正") && v.settings_note.contains("以前の設定"));
    i.settings_note = SettingsNote::Invalid {
        code: "settings_v1_needs_update".into(),
        kept: false,
    };
    let v = ja(&i);
    assert!(v.settings_note.contains("version 1"), "{}", v.settings_note);
    i.settings_note = SettingsNote::Invalid {
        code: "settings_invalid_json".into(),
        kept: false,
    };
    assert!(ja(&i).settings_note.contains("MCPは起動しません"));
}

#[test]
fn quitting_disables_every_operation_and_says_so() {
    for state in [
        ServerState::Stopped,
        ServerState::Running,
        ServerState::Error(ErrorKind::McpMissing),
    ] {
        let mut i = one(state);
        i.quitting = true;
        let v = ja(&i);
        let item = &v.instances[0];
        assert!(!item.start && !item.stop && !item.restart && !item.copy);
        assert!(!v.start_all && !v.stop_all);
        assert!(!v.autostart_enabled && !v.repair_enabled);
        assert!(!v.open_settings && !v.reload && !v.open_logs && !v.quit);
        assert!(v.tooltip.contains("終了処理中"));
    }
}

fn agg(states: &[(ServerState, Option<Hold>)], unusable: bool) -> IconKind {
    let all: Vec<Status> = states
        .iter()
        .enumerate()
        .map(|(n, (state, hold))| {
            let mut s = status(
                &format!("{n:08x}-0000-4000-8000-000000000000"),
                "x",
                9000,
                state.clone(),
            );
            s.hold = *hold;
            s
        })
        .collect();
    aggregate(&all, unusable)
}

#[test]
fn the_icon_is_the_most_urgent_state_of_all_instances() {
    use ServerState::*;
    let error = Error(ErrorKind::PortInUse);
    // No instance, all stopped: grey.
    assert_eq!(agg(&[], false), IconKind::Stopped);
    assert_eq!(
        agg(&[(Stopped, None), (Stopped, None)], false),
        IconKind::Stopped
    );
    // Running with the others stopped on purpose: green.
    assert_eq!(
        agg(&[(Running, None), (Stopped, None)], false),
        IconKind::Running
    );
    // Any start or stop in progress: yellow, over running.
    for moving in [Starting, Stopping] {
        assert_eq!(
            agg(&[(Running, None), (moving, None)], false),
            IconKind::Starting
        );
    }
    // Any error: red, over everything.
    for others in [Stopped, Starting, Running, Stopping] {
        assert_eq!(
            agg(&[(others, None), (error.clone(), None)], false),
            IconKind::Error
        );
    }
    // A crash about to be restarted is an error too (as the supervisor reports it).
    assert_eq!(
        agg(
            &[(
                Error(ErrorKind::Crashed {
                    exit: Some(1),
                    will_restart: true
                }),
                None
            )],
            false
        ),
        IconKind::Error
    );
    // An unusable settings file: red, even with nothing configured.
    assert_eq!(agg(&[], true), IconKind::Error);
    assert_eq!(agg(&[(Running, None)], true), IconKind::Error);
    // A target change waiting for approval management: red. A removed instance: only while its
    // server is being stopped.
    assert_eq!(
        agg(
            &[(Stopped, Some(Hold::TargetChanged)), (Running, None)],
            false
        ),
        IconKind::Error
    );
    assert_eq!(
        agg(&[(Stopped, Some(Hold::Removed)), (Running, None)], false),
        IconKind::Running
    );
    assert_eq!(
        agg(&[(Stopping, Some(Hold::Removed)), (Running, None)], false),
        IconKind::Starting
    );
    assert_eq!(
        agg(&[(Stopped, Some(Hold::Removed))], false),
        IconKind::Stopped
    );
    // Every pair of the four states, both orders: the priority holds.
    let rank = |k: IconKind| match k {
        IconKind::Error => 3,
        IconKind::Starting | IconKind::Stopping => 2,
        IconKind::Running => 1,
        IconKind::Stopped => 0,
    };
    let four = [Stopped, Starting, Running, error];
    for a in &four {
        for b in &four {
            let expected = rank(icon_kind(a)).max(rank(icon_kind(b)));
            let got = agg(&[(a.clone(), None), (b.clone(), None)], false);
            assert_eq!(rank(got), expected, "{a:?} + {b:?}");
            assert_eq!(got, agg(&[(b.clone(), None), (a.clone(), None)], false));
        }
    }
}

#[test]
fn the_summary_counts_configured_running_and_attention() {
    let mut all = vec![
        status(A, "Personal", 8765, ServerState::Running),
        status(B, "Work", 8766, ServerState::Stopped),
    ];
    let v = ja(&inputs(all.clone()));
    assert_eq!(v.summary, "稼働中 1 / 設定済み 2");
    assert_eq!(v.tooltip, "Memocampus MCP: 稼働中 1 / 設定済み 2");
    assert_eq!(
        view(&inputs(all.clone()), Lang::En).summary,
        "1 running / 2 configured"
    );
    all[1].snapshot.state = ServerState::Error(ErrorKind::PortInUse);
    assert_eq!(
        ja(&inputs(all.clone())).summary,
        "稼働中 1 / 設定済み 2（要確認 1）"
    );
    // A removed instance is listed but not counted as configured.
    all[1].hold = Some(Hold::Removed);
    all[1].snapshot.state = ServerState::Stopped;
    assert_eq!(ja(&inputs(all)).summary, "稼働中 1 / 設定済み 1");
    // No instance at all says how to add one.
    let empty = ja(&inputs(Vec::new()));
    assert!(empty.summary.contains("未設定"));
    assert!(!empty.start_all && !empty.stop_all);
    assert_eq!(empty.icon, IconKind::Stopped);
}

#[test]
fn start_all_and_stop_all_are_offered_only_when_they_would_do_something() {
    let v = ja(&inputs(vec![
        status(A, "Personal", 8765, ServerState::Running),
        status(B, "Work", 8766, ServerState::Running),
    ]));
    assert!(!v.start_all && v.stop_all);
    let v = ja(&inputs(vec![
        status(A, "Personal", 8765, ServerState::Stopped),
        status(B, "Work", 8766, ServerState::Error(ErrorKind::CrashLoop)),
    ]));
    assert!(v.start_all && !v.stop_all);
    let mut held = inputs(vec![status(A, "Personal", 8765, ServerState::Stopped)]);
    held.instances[0].hold = Some(Hold::TargetChanged);
    assert!(!ja(&held).start_all, "only a held instance is stopped");
}

#[test]
fn the_endpoint_is_the_running_one_while_running_and_says_which_it_is() {
    let mut running = one(ServerState::Running);
    running.instances[0].snapshot.port = Some(9001);
    running.instances[0].saved.listen_port = 9100; // edited, not yet restarted
    running.instances[0].restart_needed = true;
    let v = ja(&running).instances[0].clone();
    assert_eq!(v.endpoint, "http://127.0.0.1:9001/mcp");
    assert!(v.copy_endpoint_label.contains("実行中") && v.copy_endpoint_label.contains("9001"));
    assert_eq!(v.address, "127.0.0.1:9001");
    assert!(v.note.contains("再起動で反映"));
    let stopped = ja(&one(ServerState::Stopped)).instances[0].clone();
    assert_eq!(stopped.endpoint, "http://127.0.0.1:8765/mcp");
    assert!(stopped.copy_endpoint_label.contains("設定"));
    assert_eq!(stopped.address, "待受予定: 127.0.0.1:8765");
    // The id and the token file's location; never a token.
    assert_eq!(stopped.instance_id, format!("インスタンスID: {A}"));
    assert_eq!(
        stopped.token_file,
        format!(r"C:\Users\x\AppData\Local\Memocampus\mcp\instances\{A}\http-token")
    );
}

/// Slice 2C-3, review round 2 (R2-01): the menu shows and copies an endpoint as the running one
/// only for the very start the board recorded and the supervisor reports running. A report of
/// another start (an earlier one's port, or a report naming no start) is never shown nor copied as
/// what runs: the saved endpoint is offered instead, labelled as the saved one.
#[test]
fn only_the_confirmed_start_s_port_is_shown_and_copied_as_the_running_endpoint() {
    use crate::manager::applied_settings;
    use crate::state::LaunchId;
    const OLD_PORT: u16 = 9001; // the earlier start's, still in the report
    const SAVED_PORT: u16 = 9100; // the record's and the saved one
    let first = LaunchId {
        incarnation: 1,
        number: 1,
    };
    let second = LaunchId {
        incarnation: 1,
        number: 2,
    };
    let record = (first, instance(A, "Personal", SAVED_PORT));
    let case = |state: ServerState, port: Option<u16>, launch: Option<LaunchId>| {
        let mut i = one(ServerState::Stopped);
        let s = &mut i.instances[0];
        s.saved.listen_port = SAVED_PORT;
        s.snapshot.state = state;
        s.snapshot.port = port;
        s.snapshot.launch = launch;
        s.applied = applied_settings(&s.snapshot, Some(&record));
        i
    };
    let saved_endpoint = settings::endpoint(SAVED_PORT);
    for lang in [Lang::Ja, Lang::En] {
        let running_label = |port: u16| {
            fill(
                lang,
                Key::CopyEndpointRunning,
                &[("endpoint", &settings::endpoint(port))],
            )
        };
        let saved_label = fill(
            lang,
            Key::CopyEndpointSaved,
            &[("endpoint", &saved_endpoint)],
        );
        let running_address =
            |port: u16| fill(lang, Key::AddressRunning, &[("port", &port.to_string())]);
        let saved_address = fill(
            lang,
            Key::AddressPlanned,
            &[("port", &SAVED_PORT.to_string())],
        );

        // 1. Running, confirmed, with its port: that port, shown and copied as the running one.
        let confirmed = case(ServerState::Running, Some(SAVED_PORT), Some(first));
        assert!(matches!(
            confirmed.instances[0].applied,
            AppliedSettings::Confirmed(_)
        ));
        let v = view(&confirmed, lang).instances[0].clone();
        assert_eq!(v.endpoint, saved_endpoint, "{lang:?}");
        assert_eq!(v.copy_endpoint_label, running_label(SAVED_PORT), "{lang:?}");
        assert_eq!(v.address, running_address(SAVED_PORT), "{lang:?}");
        assert!(v.copy, "{lang:?}: the endpoint stays copyable");

        // 2. Running, but the report names another start than the record's, with its old port;
        // 3. running, and the report names no start at all.
        for (what, launch) in [("another start", Some(second)), ("no start", None)] {
            let unconfirmed = case(ServerState::Running, Some(OLD_PORT), launch);
            assert_eq!(
                unconfirmed.instances[0].applied,
                AppliedSettings::Unconfirmed,
                "{what}"
            );
            let v = view(&unconfirmed, lang).instances[0].clone();
            assert_ne!(v.address, running_address(OLD_PORT), "{lang:?} {what}");
            assert_ne!(
                v.copy_endpoint_label,
                running_label(OLD_PORT),
                "{lang:?} {what}"
            );
            assert!(
                !v.endpoint.contains(&OLD_PORT.to_string()),
                "{lang:?} {what}: {}",
                v.endpoint
            );
            // The saved endpoint, said to be the saved one, is shown and copied instead.
            assert_eq!(v.address, saved_address, "{lang:?} {what}");
            assert_eq!(v.copy_endpoint_label, saved_label, "{lang:?} {what}");
            assert_eq!(v.endpoint, saved_endpoint, "{lang:?} {what}");
            assert!(v.copy, "{lang:?} {what}");
            assert_eq!(
                v.note,
                t(lang, Key::NoteAppliedUnconfirmed),
                "{lang:?} {what}"
            );
        }

        // 4. Starting, stopping; 5. stopped, in error: the saved endpoint, even with a port left
        // in the report.
        for state in [
            ServerState::Starting,
            ServerState::Stopping,
            ServerState::Stopped,
            ServerState::Error(ErrorKind::LaunchFailed),
        ] {
            let other = case(state.clone(), Some(OLD_PORT), Some(first));
            assert!(!matches!(
                other.instances[0].applied,
                AppliedSettings::Confirmed(_)
            ));
            let v = view(&other, lang).instances[0].clone();
            assert_eq!(v.address, saved_address, "{lang:?} {state:?}");
            assert_eq!(v.copy_endpoint_label, saved_label, "{lang:?} {state:?}");
            assert_eq!(v.endpoint, saved_endpoint, "{lang:?} {state:?}");
        }
    }
}

#[test]
fn running_never_says_the_vault_is_approved_or_searchable() {
    for lang in [Lang::Ja, Lang::En] {
        let v = view(&one(ServerState::Running), lang).instances[0].clone();
        for text in [&v.vault, &v.status, &v.label, &v.note] {
            let lower = text.to_lowercase();
            assert!(
                !lower.contains("approved") || lower.contains("not"),
                "{text}"
            );
            assert!(
                !text.contains("承認済") && !text.contains("検索可能"),
                "{text}"
            );
            assert!(!lower.contains("searchable"), "{text}");
        }
        assert!(v.vault.contains("未確認") || v.vault.contains("Not confirmed"));
    }
    let refused = ja(&one(ServerState::Error(ErrorKind::VaultRefused(
        "vault_publication_pending".into(),
    ))))
    .instances[0]
        .clone();
    assert!(refused.vault.contains("vault_publication_pending"));
}

#[test]
fn the_japanese_texts_of_an_instance() {
    let mut i = one(ServerState::Running);
    i.instances[0].snapshot.port = Some(9001);
    let v = ja(&i);
    let item = &v.instances[0];
    assert_eq!(v.title, "Memocampus MCP Server");
    assert_eq!(item.label, "Personal — 稼働中");
    assert_eq!(item.status, "状態: 稼働中");
    assert_eq!(item.note, "設定: 反映済み");
    assert_eq!(item.start_label, "サーバ起動");
    assert_eq!(v.settings_note, "設定ファイル: 読み込み済み");
    let error = ja(&one(ServerState::Error(ErrorKind::PortInUse)));
    assert_eq!(
        error.instances[0].status,
        "状態: エラー（ポートが使用中です）"
    );
    assert_eq!(error.instances[0].start_label, "サーバ起動（再試行）");
    let mut held = one(ServerState::Stopped);
    held.instances[0].hold = Some(Hold::TargetChanged);
    assert_eq!(
        ja(&held).instances[0].label,
        "Personal — 要確認（Target変更）"
    );
    // Not running: nothing about the vault is known, and only that is said.
    assert_eq!(
        ja(&one(ServerState::Stopped)).instances[0].vault,
        "Vault公開: 未確認"
    );
    assert!(
        item.vault.starts_with("Vault公開: 未確認（"),
        "{}",
        item.vault
    );
}

#[test]
fn the_autostart_mark_is_the_instances_own_setting() {
    let mut i = inputs(vec![
        status(A, "Personal", 8765, ServerState::Stopped),
        status(B, "Work", 8766, ServerState::Stopped),
    ]);
    i.instances[1].saved.server_autostart = false;
    let v = ja(&i);
    assert!(v.instances[0].server_autostart);
    assert!(!v.instances[1].server_autostart);
}

#[test]
fn the_english_texts_say_the_same_things() {
    let en = |i: &Inputs| view(i, Lang::En);
    let mut i = one(ServerState::Running);
    i.instances[0].snapshot.port = Some(9001);
    let v = en(&i);
    let item = &v.instances[0];
    assert_eq!(item.label, "Personal — Running");
    assert_eq!(item.status, "Status: Running");
    assert_eq!(item.address, "127.0.0.1:9001");
    assert_eq!(
        item.copy_endpoint_label,
        "Copy endpoint (running: http://127.0.0.1:9001/mcp)"
    );
    assert!(item.vault.starts_with("Vault access: Not confirmed"));
    let stopped = en(&one(ServerState::Stopped));
    assert_eq!(
        stopped.instances[0].address,
        "Will listen on 127.0.0.1:8765"
    );
    assert_eq!(stopped.tooltip, "Memocampus MCP: 0 running / 1 configured");
    let mut held = one(ServerState::Stopped);
    held.instances[0].hold = Some(Hold::TargetChanged);
    assert!(en(&held).instances[0].note.starts_with("Target changed"));
}

/// Every combination of what the view depends on that changes a text.
fn every_input() -> Vec<Inputs> {
    let mut all = Vec::new();
    for state in ALL_STATES {
        for quitting in [false, true] {
            for hold in [None, Some(Hold::TargetChanged), Some(Hold::Removed)] {
                for restart_needed in [false, true] {
                    let mut i = one(state());
                    i.quitting = quitting;
                    i.instances[0].hold = hold;
                    i.instances[0].restart_needed = restart_needed;
                    i.instances[0].snapshot.last_exit = Some(LastExit::Graceful);
                    all.push(i);
                }
            }
        }
    }
    for autostart in [
        Autostart::NotRegistered,
        Autostart::Registered(Approval::Enabled),
        Autostart::Registered(Approval::DisabledByWindows),
        Autostart::Registered(Approval::Unknown),
        Autostart::PathMismatch(Approval::Enabled),
        Autostart::Unreadable,
    ] {
        for setting in [false, true] {
            let mut i = one(ServerState::Stopped);
            i.autostart = autostart;
            i.autostart_setting = setting;
            all.push(i);
        }
    }
    for note in [
        SettingsNote::InForce,
        SettingsNote::Invalid {
            code: "settings_invalid_json".into(),
            kept: true,
        },
        SettingsNote::Invalid {
            code: "settings_invalid_json".into(),
            kept: false,
        },
        SettingsNote::Invalid {
            code: "settings_v1_needs_update".into(),
            kept: false,
        },
    ] {
        let mut i = one(ServerState::Running);
        i.settings_note = note;
        all.push(i);
    }
    for error in ALL_OP_ERRORS {
        let mut i = one(ServerState::Running);
        i.last_error = Some(error);
        all.push(i);
    }
    all.push(inputs(Vec::new()));
    // The settings dialog asked for, shown or closing, with the tray running or quitting.
    for dialog in [DialogShown::None, DialogShown::Pending, DialogShown::Open] {
        for quitting in [false, true] {
            for state in [ServerState::Running, ServerState::Stopped] {
                let mut i = one(state);
                i.dialog = dialog;
                i.quitting = quitting;
                all.push(i);
            }
        }
    }
    all
}

const ALL_OP_ERRORS: [OpError; 12] = [
    OpError::AutostartUnreadable,
    OpError::RegistryInconsistent,
    OpError::SaveFailedUndone,
    OpError::AutostartRegisterFailed,
    OpError::SettingsCreateFailed,
    OpError::SettingsInvalidNoChange,
    OpError::AutostartChangeFailed,
    OpError::AutostartRepairFailed,
    OpError::SettingsOpenFailed,
    OpError::LogsMissing,
    OpError::LogsOpenFailed,
    OpError::CopyFailed,
];

fn texts(v: &View) -> Vec<String> {
    let mut all = vec![
        v.tooltip.clone(),
        v.title.clone(),
        v.summary.clone(),
        v.autostart_note.clone(),
        v.settings_note.clone(),
        v.settings_dialog_label.clone(),
    ];
    for i in &v.instances {
        all.extend([
            i.label.clone(),
            i.status.clone(),
            i.address.clone(),
            i.vault.clone(),
            i.note.clone(),
            i.instance_id.clone(),
            i.start_label.clone(),
            i.copy_endpoint_label.clone(),
        ]);
    }
    all
}

fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            '\u{3000}'..='\u{303F}' | '\u{3040}'..='\u{30FF}' | '\u{4E00}'..='\u{9FFF}'
            | '\u{FF00}'..='\u{FFEF}')
    })
}

#[test]
fn the_language_changes_the_words_only_never_what_can_be_done() {
    for i in every_input() {
        let (ja, en) = (view(&i, Lang::Ja), view(&i, Lang::En));
        let decisions = |v: &View| {
            (
                v.icon,
                v.start_all,
                v.stop_all,
                v.autostart_checked,
                v.autostart_enabled,
                v.repair_enabled,
                (v.open_settings, v.reload, v.open_logs, v.quit),
                v.settings_dialog,
                v.instances
                    .iter()
                    .map(|i| {
                        (
                            i.id.clone(),
                            i.start,
                            i.stop,
                            i.restart,
                            i.copy,
                            i.endpoint.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(decisions(&ja), decisions(&en), "{i:?}");
    }
}

#[test]
fn every_english_text_is_english_and_no_placeholder_is_left_in_either_language() {
    for i in every_input() {
        for lang in [Lang::Ja, Lang::En] {
            let v = view(&i, lang);
            for text in texts(&v) {
                assert!(!text.is_empty(), "{i:?}");
                assert!(!text.contains('{') && !text.contains('}'), "{text}");
                if lang == Lang::En {
                    assert!(!has_japanese(&text), "{text}");
                }
                assert!(!text.to_lowercase().contains("bearer"), "{text}");
            }
            assert!(v.tooltip.encode_utf16().count() <= 127, "{}", v.tooltip);
        }
    }
}

#[test]
fn every_state_and_every_failure_has_its_own_words() {
    for lang in [Lang::Ja, Lang::En] {
        let mut statuses: Vec<String> = ALL_STATES
            .iter()
            .filter(|s| !matches!(s(), ServerState::Error(ErrorKind::StartRefused(None))))
            .map(|s| view(&one(s()), lang).instances[0].status.clone())
            .collect();
        let count = statuses.len();
        statuses.sort();
        statuses.dedup();
        assert_eq!(statuses.len(), count, "{lang:?}: {statuses:?}");
        let mut notes: Vec<String> = ALL_OP_ERRORS
            .iter()
            .map(|e| {
                let mut i = one(ServerState::Running);
                i.last_error = Some(*e);
                view(&i, lang).settings_note
            })
            .collect();
        notes.sort();
        notes.dedup();
        assert_eq!(notes.len(), ALL_OP_ERRORS.len(), "{lang:?}");
    }
}

#[test]
fn the_tooltip_fits_what_windows_allows() {
    let many: Vec<Status> = (0..32)
        .map(|n| {
            status(
                &format!("{n:08x}-0000-4000-8000-000000000000"),
                &"長".repeat(64),
                9000 + n,
                ServerState::Error(ErrorKind::PortInUse),
            )
        })
        .collect();
    let v = ja(&inputs(many));
    assert!(v.tooltip.encode_utf16().count() <= 127, "{}", v.tooltip);
    let long = limited("あ".repeat(300));
    assert!(long.encode_utf16().count() <= 127 && long.ends_with('…'));
}

#[test]
fn every_tray_menu_id_maps_to_one_action_and_nothing_else_does() {
    let mut seen = Vec::new();
    for (id, action) in ACTION_IDS {
        assert_eq!(menu_target(id), Some(MenuTarget::Tray(action)));
        assert!(!seen.contains(&action), "{id}");
        seen.push(action);
    }
    for other in [
        "",
        "Start",
        "title",
        "summary",
        "start",
        "stop",
        "restart",
        "shutdown",
        "start_all ",
        "server_autostart",
        "settings_dialog ",
        "Settings_dialog",
        "settings",
        "dialog",
    ] {
        assert_eq!(menu_target(other), None, "{other:?}");
    }
    // The settings dialog has its own id, and it is the only one that asks for the dialog.
    let dialog: Vec<&str> = ACTION_IDS
        .iter()
        .filter(|(_, action)| *action == Action::OpenSettingsDialog)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(dialog, ["settings_dialog"]);
}

#[test]
fn an_instance_item_id_names_its_build_operation_and_instance_and_nothing_else() {
    let ops = [
        InstanceOp::Start,
        InstanceOp::Stop,
        InstanceOp::Restart,
        InstanceOp::CopyEndpoint,
        InstanceOp::CopyId,
        InstanceOp::CopyTokenFile,
    ];
    let mut ids = Vec::new();
    for build in [0, 7, u64::MAX] {
        for id in [A, B] {
            for op in ops {
                let text = instance_item_id(build, op, id);
                assert_eq!(
                    menu_target(&text),
                    Some(MenuTarget::Instance {
                        build,
                        op,
                        id: id.into()
                    })
                );
                // No name, port or position in it.
                assert!(!text.contains("Personal") && !text.contains("8765"));
                ids.push(text);
            }
        }
    }
    // Unique across builds, operations and instances, and never a tray item's id.
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count);
    assert!(ids.iter().all(|id| action_for_id(id).is_none()));
    // What is not exactly that form is nothing.
    for bad in [
        format!("i:1:start:{}", A.to_uppercase()),
        format!("i:1:start:{A}x"),
        format!("i::start:{A}"),
        format!("i:-1:start:{A}"),
        format!("i:1:delete:{A}"),
        "i:1:start:".to_owned(),
        "i:1:start:Personal".to_owned(),
        format!("x:1:start:{A}"),
        "i:1:start".to_owned(),
        format!("i:99999999999999999999999:start:{A}"),
    ] {
        assert_eq!(menu_target(&bad), None, "{bad}");
    }
}

#[test]
fn the_icons_are_one_design_in_four_state_colours() {
    let kinds = [
        IconKind::Stopped,
        IconKind::Starting,
        IconKind::Running,
        IconKind::Stopping,
        IconKind::Error,
    ];
    let icons: Vec<Vec<u8>> = kinds.iter().map(|k| icon_rgba(*k)).collect();
    // The M as it is meant to be drawn, pixel for pixel: these 15 x 15 pixels at (8, 8) of the
    // 32 x 32 icon (117 of them), and nothing else of the icon in the letter's colour.
    const EXPECTED_M: [&str; 15] = [
        "###.........###",
        "###.........###",
        "###.........###",
        "######...######",
        "######...######",
        "######...######",
        "###...###...###",
        "###...###...###",
        "###...###...###",
        "###.........###",
        "###.........###",
        "###.........###",
        "###.........###",
        "###.........###",
        "###.........###",
    ];
    let mut expected = vec![false; (ICON_SIZE * ICON_SIZE) as usize];
    for (y, row) in EXPECTED_M.iter().enumerate() {
        for (x, cell) in row.bytes().enumerate() {
            expected[(y + 8) * ICON_SIZE as usize + x + 8] = cell == b'#';
        }
    }
    assert_eq!(expected.iter().filter(|&&on| on).count(), 117);
    // The M: black on the yellow of starting and stopping, white on the others.
    let letters = [
        [255, 255, 255],
        [0, 0, 0],
        [255, 255, 255],
        [0, 0, 0],
        [255, 255, 255],
    ];
    let letter_at = |icon: &Vec<u8>, letter: [u8; 3]| {
        icon.chunks(4)
            .map(|p| p[..3] == letter && p[3] == 255)
            .collect::<Vec<_>>()
    };
    for ((icon, letter), kind) in icons.iter().zip(letters).zip(kinds) {
        assert_eq!(icon.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        assert_eq!(icon[3], 0);
        let centre = ((ICON_SIZE / 2 * ICON_SIZE + ICON_SIZE / 2) * 4) as usize;
        assert_eq!(icon[centre + 3], 255);
        assert!(letter_at(icon, letter) == expected, "{kind:?}: the M");
    }
    let colour_at = |icon: &Vec<u8>| {
        let at = ((10 * ICON_SIZE + 6) * 4) as usize;
        icon[at..at + 3].to_vec()
    };
    assert_eq!(colour_at(&icons[1]), colour_at(&icons[3]));
    // Okabe-Ito yellow, blue and vermilion.
    assert_eq!(colour_at(&icons[1]), [0xF0, 0xE4, 0x42]);
    assert_eq!(colour_at(&icons[2]), [0x00, 0x72, 0xB2]);
    assert_eq!(colour_at(&icons[4]), [0xD5, 0x5E, 0x00]);
    let mut distinct = vec![
        colour_at(&icons[0]),
        colour_at(&icons[1]),
        colour_at(&icons[2]),
        colour_at(&icons[4]),
    ];
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 4);
    let alpha = |icon: &Vec<u8>| icon.chunks(4).map(|p| p[3]).collect::<Vec<_>>();
    assert!(icons.iter().all(|icon| alpha(icon) == alpha(&icons[0])));
}

#[test]
fn a_click_on_an_older_menu_or_an_unknown_id_does_nothing() {
    let current = 5;
    assert_eq!(click("start_all", current), Click::Tray(Action::StartAll));
    assert_eq!(
        click(&instance_item_id(current, InstanceOp::Stop, A), current),
        Click::Instance(A.into(), InstanceOp::Stop)
    );
    // The same item of the menu before the last rebuild, or of one not built yet: ignored.
    for build in [0, 4, 6, u64::MAX] {
        assert_eq!(
            click(&instance_item_id(build, InstanceOp::Start, A), current),
            Click::Stale,
            "{build}"
        );
    }
    for text in ["", "title", "start", "i:5:start:Personal", "i:5:start:"] {
        assert_eq!(click(text, current), Click::Unknown, "{text:?}");
    }
}

// ---- Review round 1: F-05, F-06, F-07, and an instance named again ----

#[test]
fn every_ampersand_of_a_user_text_is_shown_as_itself_in_a_menu() {
    for (text, shown) in [
        ("R&D", "R&&D"),
        ("A&B&C", "A&&B&&C"),
        ("&&", "&&&&"),
        ("研究&開発 — 稼働中", "研究&&開発 — 稼働中"),
        ("no ampersand", "no ampersand"),
    ] {
        assert_eq!(menu_label(text), shown);
    }
    // The view keeps the text as it is: the doubling is for the menu only.
    let mut i = one(ServerState::Running);
    i.instances[0].saved.name = "R&D".into();
    let v = ja(&i);
    assert!(v.instances[0].label.starts_with("R&D — "));
    // No catalog text carries a mnemonic of its own, so doubling a whole line never breaks one.
    // The settings dialog's own buttons (Slice 2C-4) are the exception: each carries one mnemonic
    // (Alt + its letter), and none of them is ever a menu's text (the menu's code names none).
    const DIALOG_BUTTONS: [Key; 13] = [
        Key::DialogApply,
        Key::DialogAdd,
        Key::DialogDiscardNew,
        Key::DialogBrowse,
        Key::AdminRefresh,
        Key::AdminGrant,
        Key::AdminRegrant,
        Key::AdminRevoke,
        Key::DeleteInstance,
        Key::DeleteRetry,
        Key::AdminConfirm,
        Key::AdminBack,
        Key::OrphanRecover,
    ];
    for lang in [Lang::Ja, Lang::En] {
        for &key in Key::ALL {
            let text = crate::i18n::text(lang, key);
            if DIALOG_BUTTONS.contains(&key) {
                assert_eq!(text.matches('&').count(), 1, "{key:?}: one mnemonic");
            } else {
                assert!(!text.contains('&'), "{key:?}");
            }
        }
    }
    for key in DIALOG_BUTTONS {
        let name = format!("Key::{key:?}");
        assert!(!include_str!("../view.rs").contains(&name), "{name}");
        assert!(!include_str!("../ui.rs").contains(&name), "{name}");
    }
}

#[test]
fn changed_host_names_have_their_own_warning_while_the_server_runs() {
    let mut i = one(ServerState::Running);
    i.instances[0].restart_needed = true;
    i.instances[0].hosts_changed = true;
    assert_eq!(
        ja(&i).instances[0].note,
        "許可Hostに変更があります。再起動するまで以前の許可設定が有効です。"
    );
    assert_eq!(
        view(&i, Lang::En).instances[0].note,
        "Allowed hosts have changed. Previous permissions remain effective until restart."
    );
    // Another change only: the general notice, not the Host warning.
    i.instances[0].hosts_changed = false;
    assert_eq!(ja(&i).instances[0].note, "設定: 変更あり（再起動で反映）");
}

#[test]
fn regeneration_notes_never_hide_existing_attention_and_recovered_is_stopped_only() {
    use crate::manager::RegenerationStatus as Regen;

    let warnings = [
        (
            "TargetChanged",
            Some(Hold::TargetChanged),
            Previous::Ended,
            false,
            false,
            AppliedSettings::NotRunning,
            Key::NoteTargetChanged,
        ),
        (
            "Removed",
            Some(Hold::Removed),
            Previous::Ended,
            false,
            false,
            AppliedSettings::NotRunning,
            Key::NoteRemoved,
        ),
        (
            "PreviousUnconfirmed",
            None,
            Previous::Unconfirmed,
            false,
            false,
            AppliedSettings::NotRunning,
            Key::NotePreviousUnconfirmed,
        ),
        (
            "PreviousStopping",
            None,
            Previous::Stopping,
            false,
            false,
            AppliedSettings::NotRunning,
            Key::NotePreviousStopping,
        ),
        (
            "HostsChanged",
            None,
            Previous::Ended,
            true,
            false,
            AppliedSettings::NotRunning,
            Key::NoteHostsChanged,
        ),
        (
            "RestartNeeded",
            None,
            Previous::Ended,
            false,
            true,
            AppliedSettings::NotRunning,
            Key::NoteRestartNeeded,
        ),
        (
            "AppliedUnconfirmed",
            None,
            Previous::Ended,
            false,
            false,
            AppliedSettings::Unconfirmed,
            Key::NoteAppliedUnconfirmed,
        ),
    ];
    let regenerations = [Regen::Running, Regen::AwaitingExit, Regen::Recovered];
    for (name, hold, previous, hosts_changed, restart_needed, applied, expected) in warnings {
        for regeneration in regenerations {
            let mut status = status(A, "Personal", 8765, ServerState::Stopped);
            status.hold = hold;
            status.previous = previous;
            status.hosts_changed = hosts_changed;
            status.restart_needed = restart_needed;
            status.applied = applied.clone();
            status.regeneration = Some(regeneration);
            assert_eq!(
                instance_note(Lang::Ja, &status),
                t(Lang::Ja, expected),
                "{name} / {regeneration:?}"
            );
            assert_eq!(
                instance_note(Lang::En, &status),
                t(Lang::En, expected),
                "{name} / {regeneration:?}"
            );
        }
    }

    for (regeneration, expected) in [
        (Regen::Running, Key::RegenerateWorking),
        (Regen::AwaitingExit, Key::RegenerateAwaitingExit),
        (Regen::Recovered, Key::RegenerateRecovered),
    ] {
        let mut stopped = status(A, "Personal", 8765, ServerState::Stopped);
        stopped.regeneration = Some(regeneration);
        assert_eq!(instance_note(Lang::Ja, &stopped), t(Lang::Ja, expected));
        assert_eq!(instance_note(Lang::En, &stopped), t(Lang::En, expected));
    }

    let mut running = status(A, "Personal", 8765, ServerState::Running);
    running.regeneration = Some(Regen::Recovered);
    assert_eq!(
        instance_note(Lang::Ja, &running),
        t(Lang::Ja, Key::NoteInForce)
    );
    running.hosts_changed = true;
    assert_eq!(
        instance_note(Lang::Ja, &running),
        t(Lang::Ja, Key::NoteHostsChanged)
    );
}

#[test]
fn a_failed_copy_never_hides_an_unusable_file_or_a_failed_operation() {
    let mut i = one(ServerState::Stopped);
    i.copy_failed = true;
    assert!(
        ja(&i).settings_note.contains("コピー"),
        "shown when nothing else is"
    );
    i.settings_note = SettingsNote::Invalid {
        code: "settings_invalid_json".into(),
        kept: true,
    };
    assert_eq!(
        ja(&i).settings_note,
        t(Lang::Ja, Key::SettingsInvalid),
        "the file's state wins"
    );
    i.settings_note = SettingsNote::Invalid {
        code: "settings_v1_needs_update".into(),
        kept: false,
    };
    assert_eq!(ja(&i).settings_note, t(Lang::Ja, Key::SettingsLegacy));
    i.settings_note = SettingsNote::InForce;
    i.last_error = Some(OpError::RegistryInconsistent);
    assert!(
        ja(&i).settings_note.contains("MemocampusTray"),
        "the failed operation wins"
    );
}

#[test]
fn an_instance_waiting_for_its_earlier_server_cannot_start_and_says_why() {
    let mut i = one(ServerState::Stopped);
    i.instances[0].previous = Previous::Stopping;
    let v = ja(&i);
    assert!(!v.instances[0].start && !v.start_all);
    assert!(v.instances[0].note.contains("停止中"));
    assert_eq!(v.icon, IconKind::Starting, "a stop in progress");
    i.instances[0].previous = Previous::Unconfirmed;
    let v = ja(&i);
    assert!(!v.instances[0].start);
    assert!(v.instances[0].note.contains("確認できません"));
    assert_eq!(v.icon, IconKind::Error, "it needs the user");
}
