//! What the settings dialog shows (Issue #105, Slice 2C-3), as pure data and pure functions: the
//! snapshot the UI thread hands to the dialog, the texts made from it, and which instance stays
//! selected when it changes. Nothing here touches Windows, a file or a channel.
//!
//! The snapshot (`DialogSnapshot`) is made by the UI thread from what it owns, in one go under its
//! borrow (`ui`), and is read only: the dialog's window never reaches the manager, the controller or
//! a supervisor. It holds no secret: the instances' saved settings, the settings a running server
//! was started with, the supervisors' reports and the tray's own state. No token, no token path, no
//! approval (the approvals file is the Native Host's and is not read; Slice 2C-5/2C-6).
//!
//! The display contract (what is never confused or guessed):
//! - saved and applied are two columns. "Applied" is what the instance's running server was started
//!   with (the manager's record of its last committed start), shown only while the supervisor
//!   reports it `Running`; while it starts or stops it is "not known" / "not shown", and with no
//!   server it says there is none. A saved value is never shown as the applied one;
//! - the vault's publication approval is not known here and is never inferred, not from a running
//!   server, not from a missing refusal. The one fact shown is the server's own refusal at its last
//!   start, as its code, labelled as that;
//! - `allow_hosts` are Host header names, never described as client addresses;
//! - the state of a stopped or failed operations thread is said as such: the settings shown are
//!   then the last ones read, not the file's current content.

use crate::dialog_layout::RowKind;
use crate::i18n::{fill, t, Key, Lang};
use crate::manager::{AppliedSettings, Status};
use crate::settings::{endpoint, same_target, Instance};
use crate::state::{ServerState, VaultStatus};
use crate::view::{instance_note, instance_word, settings_file_line, summary_text, SettingsNote};

/// The operations thread (which reads the settings file), as the dialog may say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerHealth {
    /// It has not reported its first reading yet.
    Reading,
    /// It runs: the settings shown are its latest reading.
    Live,
    /// It ended (a panic, or it was lost): nothing is read any more; the settings shown are the
    /// last ones it read.
    Ended,
}

/// One instance as the dialog shows it: the manager's view, made in one critical section of its
/// board (`InstanceManager::statuses`): the saved settings, the supervisor's latest report, the
/// hold, and what its running server was started with (`Status::applied`, confirmed only for the
/// start that report names).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSnapshot {
    pub status: Status,
}

/// Everything the dialog shows, made at once by the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogSnapshot {
    /// In the order of the settings; removed instances after them (the manager's order).
    pub instances: Vec<InstanceSnapshot>,
    pub settings: SettingsNote,
    pub controller: ControllerHealth,
    /// A valid settings file has been taken at least once (an empty list is then "no instance",
    /// not "not read").
    pub loaded: bool,
}

/// The snapshot of what the UI owns, from the same `statuses` its menu is drawn from.
pub fn snapshot(
    statuses: Vec<Status>,
    settings: SettingsNote,
    controller: ControllerHealth,
    loaded: bool,
) -> DialogSnapshot {
    DialogSnapshot {
        instances: statuses
            .into_iter()
            .map(|status| InstanceSnapshot { status })
            .collect(),
        settings,
        controller,
        loaded,
    }
}

/// The page area's text when no instance's details are shown: the file is being read, could not
/// be read, was read and names none, or none is selected.
pub fn empty_text(snapshot: &DialogSnapshot, lang: Lang) -> String {
    if !snapshot.instances.is_empty() {
        t(lang, Key::DialogNoSelection)
    } else if snapshot.controller == ControllerHealth::Reading {
        t(lang, Key::DialogReading)
    } else if !snapshot.loaded {
        t(lang, Key::DialogNotRead)
    } else {
        t(lang, Key::NoInstances)
    }
}

/// The three pages, in the tab control's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Access,
    Connect,
}

pub const TABS: [(Tab, Key); 3] = [
    (Tab::General, Key::DialogTabGeneral),
    (Tab::Access, Key::DialogTabAccess),
    (Tab::Connect, Key::DialogTabConnect),
];

/// One row of a page: its kind and its label (a header's and a note's text is fixed too).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// The label; for a note, its text; for the header, nothing (the column titles are fixed).
    pub label: Option<Key>,
}

const fn row(kind: RowKind, label: Key) -> Row {
    Row {
        kind,
        label: Some(label),
    }
}

/// The least height of a note, in lines (review round 1, S2C3-05: the English Host header note
/// took three lines at the minimum width). The dialog measures each note at its width and font and
/// gives it more when it needs more (`dialog::lines_needed`).
pub const NOTE_LINES: u8 = 3;

const HEADER: Row = Row {
    kind: RowKind::Header,
    label: None,
};

pub const GENERAL: [Row; 10] = [
    HEADER,
    row(RowKind::Dual, Key::FieldName),
    row(RowKind::Dual, Key::FieldDescription),
    row(RowKind::Dual, Key::FieldTargetVault),
    row(RowKind::Dual, Key::FieldListenPort),
    row(RowKind::Single, Key::FieldInstanceId),
    row(RowKind::Single, Key::FieldServerAutostart),
    row(RowKind::Single, Key::FieldRuntimeStatus),
    row(RowKind::Single, Key::FieldApplied),
    row(RowKind::Single, Key::FieldAttention),
];

pub const ACCESS: [Row; 6] = [
    HEADER,
    row(RowKind::Dual, Key::FieldAllowHosts),
    row(RowKind::Single, Key::FieldHostsDifference),
    row(RowKind::Note(NOTE_LINES), Key::NoteAllowHostsMeaning),
    row(RowKind::Single, Key::FieldPublication),
    row(RowKind::Single, Key::FieldLastRefusal),
];

pub const CONNECT: [Row; 5] = [
    HEADER,
    row(RowKind::Dual, Key::FieldEndpoint),
    row(RowKind::Single, Key::FieldInstanceId),
    row(RowKind::Single, Key::FieldConnectState),
    row(RowKind::Note(NOTE_LINES), Key::NoteConnectLoopback),
];

pub fn rows(tab: Tab) -> &'static [Row] {
    match tab {
        Tab::General => &GENERAL,
        Tab::Access => &ACCESS,
        Tab::Connect => &CONNECT,
    }
}

/// How many values a page's rows hold, in order (a header and a note hold none).
pub fn value_count(rows: &[Row]) -> usize {
    rows.iter()
        .map(|row| match row.kind {
            RowKind::Single => 1,
            RowKind::Dual => 2,
            RowKind::Header | RowKind::Note(_) => 0,
        })
        .sum()
}

/// One line of the list: the instance's id (never shown as its identity: the selection is kept by
/// it), its name and its state in a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub id: String,
    pub name: String,
    pub state: String,
}

pub fn list_rows(snapshot: &DialogSnapshot, lang: Lang) -> Vec<ListRow> {
    snapshot
        .instances
        .iter()
        .map(|instance| ListRow {
            id: instance.status.id.clone(),
            name: instance.status.saved.name.clone(),
            state: instance_word(lang, &instance.status),
        })
        .collect()
}

/// The bottom line: the settings file and all instances, or that the settings are not read any
/// more (then that comes first: the rest is the last reading).
pub fn status_line(snapshot: &DialogSnapshot, lang: Lang) -> String {
    let statuses: Vec<Status> = snapshot
        .instances
        .iter()
        .map(|instance| instance.status.clone())
        .collect();
    let settings = match snapshot.controller {
        ControllerHealth::Reading => t(lang, Key::DialogReading),
        ControllerHealth::Ended => t(lang, Key::DialogControllerEnded),
        ControllerHealth::Live => settings_file_line(lang, &snapshot.settings),
    };
    // Nothing read yet, or never read: no count is made up ("no instance" would be a guess).
    if statuses.is_empty() && (snapshot.controller == ControllerHealth::Reading || !snapshot.loaded)
    {
        return settings;
    }
    let summary = summary_text(lang, &statuses);
    fill(
        lang,
        Key::DialogStatus,
        &[("settings", &settings), ("summary", &summary)],
    )
}

/// What the applied side is, for an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied<'a> {
    /// No server: nothing is applied.
    None,
    Starting,
    Stopping,
    /// Reported running, but the start reported is not the one recorded (review round 1: a report
    /// of an earlier start): not known now. Never the saved value, never "the same", never
    /// "different".
    Unknown,
    /// Reported running, and the very start recorded: what it was started with.
    Running(&'a Instance),
}

pub fn applied(instance: &InstanceSnapshot) -> Applied<'_> {
    match (&instance.status.snapshot.state, &instance.status.applied) {
        (ServerState::Running, AppliedSettings::Confirmed(applied)) => Applied::Running(applied),
        (ServerState::Running, _) => Applied::Unknown,
        (ServerState::Starting, _) => Applied::Starting,
        (ServerState::Stopping, _) => Applied::Stopping,
        (ServerState::Stopped | ServerState::Error(_), _) => Applied::None,
    }
}

/// The fields whose applied value differs from the saved one (as the manager compares them: a
/// target by name as Windows compares it, the Host names as a set).
pub fn differences(saved: &Instance, applied: &Instance) -> Vec<Key> {
    let mut keys = Vec::new();
    if saved.name != applied.name {
        keys.push(Key::FieldName);
    }
    if saved.description != applied.description {
        keys.push(Key::FieldDescription);
    }
    if !same_target(&saved.vault_path, &applied.vault_path) {
        keys.push(Key::FieldTargetVault);
    }
    if saved.listen_port != applied.listen_port {
        keys.push(Key::FieldListenPort);
    }
    if host_set(&saved.allow_hosts) != host_set(&applied.allow_hosts) {
        keys.push(Key::FieldAllowHosts);
    }
    keys
}

fn host_set(hosts: &[String]) -> Vec<String> {
    let mut set: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
    set.sort();
    set.dedup();
    set
}

fn hosts_text(lang: Lang, hosts: &[String]) -> String {
    if hosts.is_empty() {
        t(lang, Key::ValueNone)
    } else {
        hosts.join(", ")
    }
}

fn description_text(lang: Lang, description: &Option<String>) -> String {
    description
        .clone()
        .unwrap_or_else(|| t(lang, Key::ValueNone))
}

/// The applied side of one dual row, given how to read a value from the applied settings.
fn applied_value(lang: Lang, applied: &Applied, value: impl Fn(&Instance) -> String) -> String {
    match applied {
        Applied::Running(instance) => value(instance),
        Applied::None => t(lang, Key::ValueNotRunning),
        Applied::Starting => t(lang, Key::ValueStarting),
        Applied::Stopping => t(lang, Key::ValueStopping),
        Applied::Unknown => t(lang, Key::ValueUnknown),
    }
}

/// The values of one page for one instance, in the order of its rows (`value_count`).
pub fn values(tab: Tab, instance: &InstanceSnapshot, lang: Lang) -> Vec<String> {
    let saved = &instance.status.saved;
    let applied = applied(instance);
    let side = |value: &dyn Fn(&Instance) -> String| applied_value(lang, &applied, value);
    match tab {
        Tab::General => {
            let applied_line = match &applied {
                Applied::Running(running) => {
                    let differ = differences(saved, running);
                    if differ.is_empty() {
                        t(lang, Key::AppliedSame)
                    } else {
                        let fields: Vec<String> =
                            differ.into_iter().map(|key| t(lang, key)).collect();
                        fill(
                            lang,
                            Key::AppliedDiffers,
                            &[("fields", &fields.join(&t(lang, Key::ListSeparator)))],
                        )
                    }
                }
                Applied::None => t(lang, Key::AppliedNone),
                Applied::Starting => t(lang, Key::AppliedStarting),
                Applied::Stopping => t(lang, Key::AppliedStopping),
                Applied::Unknown => t(lang, Key::ValueUnknown),
            };
            vec![
                saved.name.clone(),
                side(&|i| i.name.clone()),
                description_text(lang, &saved.description),
                side(&|i| description_text(lang, &i.description)),
                saved.vault_path.clone(),
                side(&|i| i.vault_path.clone()),
                saved.listen_port.to_string(),
                side(&|i| i.listen_port.to_string()),
                instance.status.id.clone(),
                t(
                    lang,
                    if saved.server_autostart {
                        Key::ValueYes
                    } else {
                        Key::ValueNo
                    },
                ),
                instance_word(lang, &instance.status),
                applied_line,
                instance_note(lang, &instance.status),
            ]
        }
        Tab::Access => {
            let difference = match &applied {
                Applied::Running(running) => {
                    if host_set(&saved.allow_hosts) == host_set(&running.allow_hosts) {
                        t(lang, Key::HostsSame)
                    } else {
                        t(lang, Key::HostsDiffer)
                    }
                }
                Applied::None => t(lang, Key::AppliedNone),
                Applied::Starting => t(lang, Key::ValueStarting),
                Applied::Stopping => t(lang, Key::ValueStopping),
                Applied::Unknown => t(lang, Key::ValueUnknown),
            };
            let refusal = match &instance.status.snapshot.vault {
                VaultStatus::Refused(code) => fill(lang, Key::RefusalCode, &[("code", code)]),
                VaultStatus::Unknown => t(lang, Key::ValueNone),
            };
            vec![
                hosts_text(lang, &saved.allow_hosts),
                side(&|i| hosts_text(lang, &i.allow_hosts)),
                difference,
                // Never derived from anything: not known in this dialog (Slice 2C-5/2C-6).
                t(lang, Key::ValuePublicationUnknown),
                refusal,
            ]
        }
        Tab::Connect => {
            // The address the server reported while it runs (as the menu shows it), else none.
            let running_port = match (
                &instance.status.snapshot.state,
                instance.status.snapshot.port,
            ) {
                (ServerState::Running, Some(port)) => Some(port),
                _ => None,
            };
            let running = match (&applied, running_port) {
                (Applied::Running(_), Some(port)) => endpoint(port),
                (Applied::Running(_), None) => t(lang, Key::ValueUnknown),
                _ => applied_value(lang, &applied, |_| String::new()),
            };
            let state = match (&applied, running_port) {
                (Applied::Running(_), Some(port)) if port == saved.listen_port => {
                    t(lang, Key::ConnectSame)
                }
                (Applied::Running(_), Some(_)) => t(lang, Key::ConnectDiffers),
                (Applied::Running(_), None) | (Applied::Unknown, _) => t(lang, Key::ValueUnknown),
                (Applied::None, _) => t(lang, Key::AppliedNone),
                (Applied::Starting, _) => t(lang, Key::AppliedStarting),
                (Applied::Stopping, _) => t(lang, Key::AppliedStopping),
            };
            vec![saved.endpoint(), running, instance.status.id.clone(), state]
        }
    }
}

/// Which row is selected after the list changed: the same instance (by its id, never by its row,
/// its name or its place) if it is still listed; else, when one was selected, the row that is now
/// where it was (or the last); else the first; none in an empty list.
pub fn reselect(
    previous: Option<&str>,
    previous_row: Option<usize>,
    ids: &[&str],
) -> Option<usize> {
    if ids.is_empty() {
        return None;
    }
    if let Some(id) = previous {
        if let Some(at) = ids.iter().position(|candidate| *candidate == id) {
            return Some(at);
        }
        return Some(previous_row.unwrap_or(0).min(ids.len() - 1));
    }
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog_layout::{self, page_height};
    use crate::manager::{applied_settings, Hold, Previous};
    use crate::state::{ErrorKind, LaunchId, Snapshot};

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

    fn status(saved: Instance, state: ServerState, port: Option<u16>) -> Status {
        Status {
            id: saved.id.clone(),
            saved,
            snapshot: Snapshot {
                state,
                port,
                ..Snapshot::initial()
            },
            hold: None,
            applied: AppliedSettings::NotRunning,
            restart_needed: false,
            hosts_changed: false,
            previous: Previous::Ended,
            incarnation: 1,
        }
    }

    const LAUNCH: LaunchId = LaunchId {
        incarnation: 1,
        number: 1,
    };

    /// One instance whose last committed start was given `applied` (`None`: no record), and whose
    /// report names that start: what runs is decided by the manager's own rule.
    fn one(mut status: Status, applied: Option<Instance>) -> DialogSnapshot {
        status.snapshot.launch = Some(LAUNCH);
        let record = applied.map(|settings| (LAUNCH, settings));
        status.applied = applied_settings(&status.snapshot, record.as_ref());
        snapshot(
            vec![status],
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        )
    }

    #[test]
    fn every_page_has_one_value_per_value_slot_in_both_languages_and_fits_the_minimum_size() {
        let saved = instance(A, "Alpha", 8765);
        let cases = [
            one(
                status(saved.clone(), ServerState::Running, Some(8765)),
                Some(saved.clone()),
            ),
            one(
                status(saved.clone(), ServerState::Stopped, None),
                Some(saved.clone()),
            ),
            one(status(saved.clone(), ServerState::Starting, None), None),
            one(status(saved.clone(), ServerState::Stopping, None), None),
            one(
                status(saved.clone(), ServerState::Running, Some(8765)),
                None,
            ),
        ];
        for lang in [Lang::Ja, Lang::En] {
            for case in &cases {
                for (tab, _) in TABS {
                    let shown = values(tab, &case.instances[0], lang);
                    assert_eq!(shown.len(), value_count(rows(tab)), "{tab:?}");
                    assert!(shown.iter().all(|v| !v.is_empty()), "{tab:?}: {shown:?}");
                }
            }
        }
        // Every page's rows fit the page area of the minimum dialog at every DPI (the longest page
        // is the one `dialog_layout` checks).
        for dpi in [96, 120, 144, 192] {
            let line = dialog_layout::scale(16, dpi);
            let general = page_height(dpi, line, &GENERAL.map(|r| r.kind));
            for (tab, _) in TABS {
                let kinds: Vec<RowKind> = rows(tab).iter().map(|r| r.kind).collect();
                assert!(page_height(dpi, line, &kinds) <= general, "{tab:?}");
            }
        }
    }

    #[test]
    fn saved_and_applied_are_two_columns_and_a_saved_value_is_never_shown_as_applied() {
        // Running with the settings it was started with, then the file changes its port and name.
        let started = instance(A, "Alpha", 8765);
        let mut saved = started.clone();
        saved.listen_port = 9100;
        saved.name = "Alpha 2".into();
        saved.allow_hosts = vec!["mcp.example:443".into()];
        let shot = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(started.clone()),
        );
        let general = values(Tab::General, &shot.instances[0], Lang::En);
        assert_eq!(&general[0..2], ["Alpha 2", "Alpha"]);
        assert_eq!(&general[6..8], ["9100", "8765"]);
        assert_eq!(
            general[11],
            "Differs from the saved configuration (restart to apply): Instance name, Listen port, Allowed Host headers"
        );
        let access = values(Tab::Access, &shot.instances[0], Lang::En);
        assert_eq!(&access[0..2], ["mcp.example:443", "(none)"]);
        assert_eq!(
            access[2],
            "Differs from the saved configuration. The previous permissions remain effective until restart."
        );
        let connect = values(Tab::Connect, &shot.instances[0], Lang::En);
        assert_eq!(
            &connect[0..2],
            ["http://127.0.0.1:9100/mcp", "http://127.0.0.1:8765/mcp"]
        );
        assert_eq!(
            connect[3],
            "Listening on another endpoint than the saved one (restart to apply)"
        );
        // The same, with the saved settings in effect.
        let same = one(
            status(started.clone(), ServerState::Running, Some(8765)),
            Some(started.clone()),
        );
        let general = values(Tab::General, &same.instances[0], Lang::Ja);
        assert_eq!(general[11], "保存済みの設定で稼働中です");
        // Host names differing only in case and order are the same set (as the server matches them).
        let mut a = started.clone();
        a.allow_hosts = vec!["B.example:1".into(), "a.example:2".into()];
        let mut b = started.clone();
        b.allow_hosts = vec!["a.example:2".into(), "b.example:1".into()];
        assert!(differences(&a, &b).is_empty());
        // A target named differently but the same to Windows is not a difference.
        let mut c = started.clone();
        c.vault_path = c.vault_path.to_uppercase().replace('\\', "/");
        assert!(differences(&started, &c).is_empty());
    }

    #[test]
    fn with_no_running_server_nothing_is_shown_as_applied() {
        let saved = instance(A, "Alpha", 8765);
        // The manager still records the last start after the server stopped: never shown then.
        for state in [
            ServerState::Stopped,
            ServerState::Error(ErrorKind::PortInUse),
            ServerState::Error(ErrorKind::Crashed {
                exit: Some(1),
                will_restart: true,
            }),
        ] {
            let shot = one(
                status(saved.clone(), state.clone(), None),
                Some(saved.clone()),
            );
            assert_eq!(
                shot.instances[0].status.applied,
                AppliedSettings::NotRunning,
                "{state:?}"
            );
            let general = values(Tab::General, &shot.instances[0], Lang::En);
            for applied in [&general[1], &general[3], &general[5], &general[7]] {
                assert_eq!(applied, "No server is running", "{state:?}");
            }
            assert_eq!(general[11], "Not running, so no configuration is applied");
            let connect = values(Tab::Connect, &shot.instances[0], Lang::En);
            assert_eq!(connect[1], "No server is running");
        }
        // Starting and stopping: not known / not shown, even with a record of an earlier start.
        let starting = one(
            status(saved.clone(), ServerState::Starting, None),
            Some(saved.clone()),
        );
        assert_eq!(
            starting.instances[0].status.applied,
            AppliedSettings::Unconfirmed
        );
        let general = values(Tab::General, &starting.instances[0], Lang::En);
        assert_eq!(general[1], "Not known while the server is starting");
        let stopping = one(
            status(saved.clone(), ServerState::Stopping, None),
            Some(saved.clone()),
        );
        assert_eq!(
            values(Tab::General, &stopping.instances[0], Lang::En)[1],
            "Not shown while the server is stopping"
        );
        // Running with no record (not expected): not known, never the saved value.
        let unknown = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            None,
        );
        let general = values(Tab::General, &unknown.instances[0], Lang::En);
        assert_eq!(general[1], "Not known");
        assert_ne!(general[1], general[0]);
    }

    #[test]
    fn a_held_or_removed_instance_says_so_with_the_menus_words() {
        let saved = instance(B, "Beta", 8766);
        let mut held = status(saved.clone(), ServerState::Stopped, None);
        held.hold = Some(Hold::TargetChanged);
        let shot = one(held, None);
        let general = values(Tab::General, &shot.instances[0], Lang::Ja);
        assert_eq!(general[10], "要確認（Target変更）");
        assert!(general[12].starts_with("Target変更"), "{}", general[12]);
        assert_eq!(list_rows(&shot, Lang::Ja)[0].state, "要確認（Target変更）");
        let mut removed = status(saved, ServerState::Stopped, None);
        removed.hold = Some(Hold::Removed);
        let shot = one(removed, None);
        assert_eq!(list_rows(&shot, Lang::En)[0].state, "Removed");
    }

    #[test]
    fn the_status_line_says_when_the_settings_are_not_read_any_more() {
        let saved = instance(A, "Alpha", 8765);
        let mut shot = one(status(saved, ServerState::Running, Some(8765)), None);
        assert_eq!(
            status_line(&shot, Lang::En),
            "Configuration file: Loaded / 1 running / 1 configured"
        );
        shot.controller = ControllerHealth::Ended;
        let line = status_line(&shot, Lang::En);
        assert!(
            line.starts_with("Configuration processing has stopped."),
            "{line}"
        );
        assert!(
            !line.contains("Loaded"),
            "the last reading is not shown as current: {line}"
        );
        shot.controller = ControllerHealth::Reading;
        assert!(status_line(&shot, Lang::Ja).starts_with("設定ファイルを読み込み中"));
        shot.controller = ControllerHealth::Live;
        shot.settings = SettingsNote::Invalid {
            code: "settings_invalid_json".into(),
            kept: true,
        };
        assert!(status_line(&shot, Lang::En).starts_with("Configuration file: Invalid"));
        let empty = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        assert!(list_rows(&empty, Lang::En).is_empty());
        assert_eq!(
            status_line(&empty, Lang::En),
            "Configuration file: Loaded / MCP instances: none (add them in the configuration file)"
        );
    }

    /// The dialog takes a confirmed record as applied only while the report says running: whatever
    /// it is handed (a second guard behind the manager's own rule).
    #[test]
    fn a_confirmed_record_counts_only_while_the_server_is_reported_running() {
        let saved = instance(A, "Alpha", 8765);
        for (state, expected) in [
            (ServerState::Starting, Key::ValueStarting),
            (ServerState::Stopping, Key::ValueStopping),
            (ServerState::Stopped, Key::ValueNotRunning),
            (
                ServerState::Error(ErrorKind::PortInUse),
                Key::ValueNotRunning,
            ),
        ] {
            let mut s = status(saved.clone(), state.clone(), None);
            s.applied = AppliedSettings::Confirmed(saved.clone());
            let shot = snapshot(vec![s], SettingsNote::InForce, ControllerHealth::Live, true);
            assert!(
                !matches!(applied(&shot.instances[0]), Applied::Running(_)),
                "{state:?}"
            );
            let general = values(Tab::General, &shot.instances[0], Lang::En);
            assert_eq!(general[1], t(Lang::En, expected), "{state:?}");
        }
    }

    /// Review round 1 (S2C3-07): "being read", "could not be read" and "read, no instance" are
    /// three things, never one empty list.
    #[test]
    fn an_empty_list_says_whether_the_file_is_being_read_could_not_be_read_or_names_none() {
        let empty =
            |controller, loaded, settings| snapshot(Vec::new(), settings, controller, loaded);
        let reading = empty(ControllerHealth::Reading, false, SettingsNote::InForce);
        assert_eq!(
            empty_text(&reading, Lang::En),
            "Reading the configuration file…"
        );
        assert_eq!(
            status_line(&reading, Lang::En),
            "Reading the configuration file…"
        );
        let ended = empty(ControllerHealth::Ended, false, SettingsNote::InForce);
        assert_eq!(
            empty_text(&ended, Lang::En),
            "The configuration file could not be read, so no instance can be shown."
        );
        assert!(!status_line(&ended, Lang::En).contains("none"));
        let invalid = empty(
            ControllerHealth::Live,
            false,
            SettingsNote::Invalid {
                code: "settings_invalid_json".into(),
                kept: false,
            },
        );
        assert_eq!(
            empty_text(&invalid, Lang::Ja),
            t(Lang::Ja, Key::DialogNotRead)
        );
        let none = empty(ControllerHealth::Live, true, SettingsNote::InForce);
        assert_eq!(empty_text(&none, Lang::En), t(Lang::En, Key::NoInstances));
        assert!(status_line(&none, Lang::En).ends_with(&t(Lang::En, Key::NoInstances)));
        // Read before, then the thread ended: still "no instance", from the last reading.
        let ended_after = empty(ControllerHealth::Ended, true, SettingsNote::InForce);
        assert_eq!(
            empty_text(&ended_after, Lang::En),
            t(Lang::En, Key::NoInstances)
        );
        // With instances, the page asks for a selection.
        let saved = instance(A, "Alpha", 8765);
        let one_listed = one(status(saved, ServerState::Stopped, None), None);
        assert_eq!(
            empty_text(&one_listed, Lang::En),
            t(Lang::En, Key::DialogNoSelection)
        );
        // The notes are at least three lines (the English Host header note needs them).
        for (tab, _) in TABS {
            for row in rows(tab) {
                if let RowKind::Note(lines) = row.kind {
                    assert!(lines >= NOTE_LINES, "{tab:?}");
                }
            }
        }
    }

    #[test]
    fn the_publication_approval_is_never_inferred() {
        let saved = instance(A, "Alpha", 8765);
        // Running, stopped, refused: the approval line is the same "not available" each time; the
        // only fact shown is the server's own refusal, as its code.
        let running = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(saved.clone()),
        );
        let mut refused = status(
            saved.clone(),
            ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into())),
            None,
        );
        refused.snapshot.vault = VaultStatus::Refused("vault_publication_pending".into());
        let refused = one(refused, None);
        for shot in [&running, &refused] {
            for lang in [Lang::Ja, Lang::En] {
                let access = values(Tab::Access, &shot.instances[0], lang);
                assert_eq!(access[3], t(lang, Key::ValuePublicationUnknown));
                for value in &access {
                    let lower = value.to_lowercase();
                    assert!(
                        !lower.contains("approved") && !value.contains("承認済"),
                        "{value}"
                    );
                }
            }
        }
        assert_eq!(
            values(Tab::Access, &running.instances[0], Lang::En)[4],
            "(none)"
        );
        assert_eq!(
            values(Tab::Access, &refused.instances[0], Lang::En)[4],
            "vault_publication_pending (the server refused to start)"
        );
        // Allowed hosts are explained as Host headers, never as client addresses.
        let note = t(Lang::En, Key::NoteAllowHostsMeaning);
        assert!(note.contains("Host header") && note.contains("not a list of allowed client IP"));
    }

    #[test]
    fn the_snapshot_holds_no_secret_and_no_token_location() {
        let mut saved = instance(A, "Alpha", 8765);
        saved.description = Some("work notes".into());
        saved.allow_hosts = vec!["mcp.example:443".into()];
        let shot = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(saved),
        );
        let all = format!("{shot:?}");
        for banned in ["token", "Token", "http-token", "mcp-publications", "Bearer"] {
            assert!(!all.contains(banned), "{banned}: {all}");
        }
        for lang in [Lang::Ja, Lang::En] {
            for (tab, _) in TABS {
                for value in values(tab, &shot.instances[0], lang) {
                    assert!(!value.contains("http-token"), "{value}");
                }
            }
        }
    }

    #[test]
    fn the_selection_follows_the_instance_id_never_the_row_or_the_name() {
        let ids = [A, B];
        // The same id, wherever it moved.
        assert_eq!(reselect(Some(B), Some(1), &[B, A]), Some(0));
        assert_eq!(reselect(Some(A), Some(0), &ids), Some(0));
        // Renamed: the id is the same, so is the selection (names are not looked at).
        assert_eq!(reselect(Some(B), Some(1), &ids), Some(1));
        // Gone: the row now where it was, or the last; never a row that does not exist.
        let c = "3b241101-e2bb-4255-8caf-4136c566a962";
        assert_eq!(reselect(Some(c), Some(1), &ids), Some(1));
        assert_eq!(reselect(Some(c), Some(5), &ids), Some(1));
        assert_eq!(reselect(Some(c), None, &ids), Some(0));
        // Nothing selected before: the first. An empty list: none.
        assert_eq!(reselect(None, None, &ids), Some(0));
        assert_eq!(reselect(Some(A), Some(0), &[]), None);
        assert_eq!(reselect(None, None, &[]), None);
        // 32 instances (the most a file may name) and one more removed.
        let many: Vec<String> = (0..33)
            .map(|n| format!("00000000-0000-4000-8000-{n:012}"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(reselect(Some(refs[31]), Some(31), &refs), Some(31));
        assert_eq!(reselect(Some(refs[32]), Some(32), &refs[..32]), Some(31));
    }

    #[test]
    fn the_list_keeps_the_settings_order_and_two_instances_of_one_name_stay_apart() {
        // The file forbids two names alike; a removed instance named like a new one may still be
        // listed: the rows are told apart by their ids.
        let mut gone = status(instance(B, "Alpha", 8766), ServerState::Stopped, None);
        gone.hold = Some(Hold::Removed);
        let shot = snapshot(
            vec![
                status(instance(A, "Alpha", 8765), ServerState::Running, Some(8765)),
                gone,
            ],
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        let rows = list_rows(&shot, Lang::En);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [A, B]
        );
        assert_eq!(rows[0].name, rows[1].name);
        assert_eq!(rows[1].state, "Removed");
    }
}
