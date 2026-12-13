//! What the tray shows, as a pure function of what is known: the icon, the tooltip and every menu
//! item's text, enabled state and check mark, for the tray as a whole and for each MCP instance.
//! The UI thread only applies a `View`; nothing here touches Windows, so every rule below is
//! unit-tested.
//!
//! Rules (Issue #67, Slice 2; Issue #105, Slice 2B): a button is never enabled for an operation the
//! state does not allow; a state is never shown that a supervisor has not reported (no "Running" on
//! a click); "Running" says nothing about the vault, which has its own line, never "approved" or
//! "searchable"; the icon is the most urgent of the instances' states (error, then a start or stop
//! in progress, then running, else stopped).
//!
//! Every text comes from the catalog (`i18n`) in the language the view is asked for (Issue #78). The
//! language changes words only: which items are enabled, the icon and the check marks are decided
//! from the state alone, the same in every language.
//!
//! Menu ids: the tray's own items have fixed ids (`ACTION_IDS`); an instance's items carry the menu's
//! build number, the operation and the instance id (`i:<build>:<op>:<id>`), never a name, a port or a
//! position. A click on an item of a menu that has since been rebuilt, or for an instance that is no
//! longer there, is recognised as such and ignored.

use crate::autostart::{Approval, Autostart};
use crate::controller::OpError;
use crate::i18n::{fill, t, Key, Lang};
use crate::manager::{AppliedSettings, Hold, Previous, Status};
use crate::settings;
use crate::state::{DeletionBlock, ErrorKind, ServerState, VaultStatus};
pub use crate::uiflow::DialogShown;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error,
}

pub fn icon_kind(state: &ServerState) -> IconKind {
    match state {
        ServerState::Stopped => IconKind::Stopped,
        ServerState::Starting => IconKind::Starting,
        ServerState::Running => IconKind::Running,
        ServerState::Stopping => IconKind::Stopping,
        ServerState::Error(_) => IconKind::Error,
    }
}

/// The colour of each state: grey, yellow (starting and stopping), blue (running), vermilion
/// (error); yellow, blue and vermilion from the Okabe-Ito palette, chosen to be easier to tell apart
/// for more kinds of colour vision (an improvement, not a guarantee for every kind).
pub fn icon_color(kind: IconKind) -> [u8; 3] {
    match kind {
        IconKind::Stopped => [128, 128, 128],
        IconKind::Starting | IconKind::Stopping => [0xF0, 0xE4, 0x42],
        IconKind::Running => [0x00, 0x72, 0xB2],
        IconKind::Error => [0xD5, 0x5E, 0x00],
    }
}

pub const ICON_SIZE: u32 = 32;

/// The same "M" on a coloured disc for every state, drawn here (no image file, no decoder).
pub fn icon_rgba(kind: IconKind) -> Vec<u8> {
    // A 5 x 5 letter M, each cell 3 x 3 pixels, centred.
    const M: [&str; 5] = ["X...X", "XX.XX", "X.X.X", "X...X", "X...X"];
    let [r, g, b] = icon_color(kind);
    // Black on the light yellow (white would barely show), white on every other colour.
    let letter = match kind {
        IconKind::Starting | IconKind::Stopping => [0, 0, 0],
        IconKind::Stopped | IconKind::Running | IconKind::Error => [255, 255, 255],
    };
    let size = ICON_SIZE as i32;
    let centre = (size - 1) as f32 / 2.0;
    let mut pixels = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - centre, y as f32 - centre);
            let distance = (dx * dx + dy * dy).sqrt();
            let at = ((y * size + x) * 4) as usize;
            if distance > 15.0 {
                continue; // transparent outside the disc
            }
            let (cell_x, cell_y) = ((x - 8) / 3, (y - 8) / 3);
            let in_letter = (8..23).contains(&x)
                && (8..23).contains(&y)
                && M[cell_y as usize].as_bytes()[cell_x as usize] == b'X';
            let rim = distance > 13.0;
            let colour = if in_letter {
                letter
            } else if rim {
                [r / 2, g / 2, b / 2]
            } else {
                [r, g, b]
            };
            pixels[at..at + 4].copy_from_slice(&[colour[0], colour[1], colour[2], 255]);
        }
    }
    pixels
}

/// What the settings file says about the settings in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsNote {
    /// The file is valid and in force.
    InForce,
    /// The file cannot be used (a fixed code). `kept`: earlier valid settings stay in force;
    /// otherwise there are none and nothing was started.
    Invalid { code: String, kept: bool },
}

#[derive(Debug, Clone)]
pub struct Inputs {
    pub instances: Vec<Status>,
    pub settings_note: SettingsNote,
    pub deletions_unavailable: bool,
    pub autostart_setting: bool,
    pub autostart: Autostart,
    /// The last operation of the operations thread that failed (a fixed code), until the next
    /// succeeds.
    pub last_error: Option<OpError>,
    /// The last copy to the clipboard failed. Shown only while nothing that matters more (a failed
    /// operation, a settings file that cannot be used) is to be shown, and forgotten at the next
    /// operation or controller report.
    pub copy_failed: bool,
    pub quitting: bool,
    /// The settings dialog (Slice 2C-2): while it is asked for, shown or closing, every tray
    /// operation is shown disabled (and refused when it arrives anyway: `ui`).
    pub dialog: DialogShown,
    /// The application directory, for the token file's location (a path, never its content).
    pub app_dir: std::path::PathBuf,
}

impl Inputs {
    /// Whether the tray's operations are offered at all: not while quitting, not while the
    /// settings dialog is asked for, shown or closing.
    fn live(&self) -> bool {
        !self.quitting && self.dialog == DialogShown::None
    }
}

/// One instance's submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceView {
    pub id: String,
    /// The submenu's own text: the name and the state.
    pub label: String,
    pub status: String,
    pub address: String,
    pub vault: String,
    /// The settings or the hold, in a line.
    pub note: String,
    pub instance_id: String,
    pub start_label: String,
    pub start: bool,
    pub stop: bool,
    pub restart: bool,
    /// The instance's `server_autostart` in the saved settings: a check mark nobody can click
    /// (it is changed in the settings file).
    pub server_autostart: bool,
    pub copy_endpoint_label: String,
    /// What "copy endpoint" copies: the running server's address while it runs, else the saved one.
    pub endpoint: String,
    pub token_file: String,
    pub copy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub icon: IconKind,
    pub tooltip: String,
    pub title: String,
    pub summary: String,
    pub instances: Vec<InstanceView>,
    pub start_all: bool,
    pub stop_all: bool,
    pub autostart_checked: bool,
    pub autostart_enabled: bool,
    pub autostart_note: String,
    pub repair_enabled: bool,
    pub settings_note: String,
    pub open_settings: bool,
    pub reload: bool,
    pub open_logs: bool,
    pub quit: bool,
    /// "MCP server settings…", or, while the dialog is shown, the line that says so and brings it
    /// to the front.
    pub settings_dialog: bool,
    pub settings_dialog_label: String,
}

fn error_key(kind: &ErrorKind) -> Key {
    match kind {
        ErrorKind::SettingsInvalid(_) => Key::ErrorSettingsInvalid,
        ErrorKind::McpMissing => Key::ErrorMcpMissing,
        ErrorKind::LaunchFailed => Key::ErrorLaunchFailed,
        ErrorKind::PortInUse => Key::ErrorPortInUse,
        ErrorKind::ListenFailed(_) => Key::ErrorListenFailed,
        ErrorKind::VaultRefused(_) => Key::ErrorVaultRefused,
        ErrorKind::StartRefused(_) => Key::ErrorStartRefused,
        ErrorKind::StartTimeout => Key::ErrorStartTimeout,
        ErrorKind::Crashed {
            will_restart: true, ..
        } => Key::ErrorCrashedRestarting,
        ErrorKind::Crashed { .. } => Key::ErrorCrashed,
        ErrorKind::CrashLoop => Key::ErrorCrashLoop,
        ErrorKind::Held(_) => Key::ErrorHeld,
        ErrorKind::DeletionBlocked(reason) => deletion_key(*reason),
        ErrorKind::PreviousNotEnded => Key::ErrorPreviousNotEnded,
    }
}

fn deletion_key(reason: DeletionBlock) -> Key {
    match reason {
        DeletionBlock::Pending => Key::DeletionPending,
        DeletionBlock::Unavailable => Key::DeletionUnavailable,
    }
}

/// The state in a word or two ("稼働中", "Error (port is already in use)").
fn state_word(lang: Lang, state: &ServerState) -> String {
    match state {
        ServerState::Stopped => t(lang, Key::StateStopped),
        ServerState::Starting => t(lang, Key::StateStarting),
        ServerState::Running => t(lang, Key::StateRunning),
        ServerState::Stopping => t(lang, Key::StateStopping),
        ServerState::Error(kind) => fill(
            lang,
            Key::StateError,
            &[("error", &t(lang, error_key(kind)))],
        ),
    }
}

/// An instance's word: a held instance that is not stopping says it needs attention. (Also the
/// settings dialog's state column, Slice 2C-3: one vocabulary for both.)
pub fn instance_word(lang: Lang, status: &Status) -> String {
    let settled = matches!(
        status.snapshot.state,
        ServerState::Stopped | ServerState::Error(_)
    );
    match status.hold {
        Some(Hold::TargetChanged) if settled => t(lang, Key::StateHeld),
        Some(Hold::Removed) if settled => t(lang, Key::StateRemoved),
        _ => state_word(lang, &status.snapshot.state),
    }
}

fn op_error_key(error: OpError) -> Key {
    match error {
        OpError::AutostartUnreadable => Key::OpAutostartUnreadable,
        OpError::RegistryInconsistent => Key::OpRegistryInconsistent,
        OpError::SaveFailedUndone => Key::OpSaveFailedUndone,
        OpError::AutostartRegisterFailed => Key::OpAutostartRegisterFailed,
        OpError::SettingsCreateFailed => Key::OpSettingsCreateFailed,
        OpError::SettingsInvalidNoChange => Key::OpSettingsInvalidNoChange,
        OpError::AutostartChangeFailed => Key::OpAutostartChangeFailed,
        OpError::AutostartRepairFailed => Key::OpAutostartRepairFailed,
        OpError::SettingsOpenFailed => Key::OpSettingsOpenFailed,
        OpError::LogsMissing => Key::OpLogsMissing,
        OpError::LogsOpenFailed => Key::OpLogsOpenFailed,
        OpError::CopyFailed => Key::OpCopyFailed,
    }
}

fn autostart_note(lang: Lang, setting: bool, actual: Autostart) -> (String, bool) {
    let key = match (actual, setting) {
        (Autostart::NotRegistered, false) => Key::AutostartOff,
        (Autostart::NotRegistered, true) => Key::AutostartNotRegistered,
        (Autostart::Registered(Approval::Enabled), true) => Key::AutostartRegistered,
        (Autostart::Registered(Approval::Enabled), false) => Key::AutostartLeftRegistered,
        (Autostart::Registered(Approval::DisabledByWindows), _) => Key::AutostartDisabledByWindows,
        (Autostart::Registered(Approval::Unknown), _) => Key::AutostartApprovalUnknown,
        (Autostart::PathMismatch(_), _) => Key::AutostartPathMismatch,
        (Autostart::Unreadable, _) => Key::AutostartUnreadable,
    };
    (t(lang, key), matches!(actual, Autostart::PathMismatch(_)))
}

/// The tooltip is limited to 127 UTF-16 units by Windows.
fn limited(text: String) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in text.chars() {
        units += c.len_utf16();
        if units > 126 {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

/// The icon for all instances together: Error > a start or stop in progress > Running > Stopped.
/// A settings file that cannot be used, and an instance held for a changed target, count as errors
/// (each needs the user). A removed instance counts only while its server is still being stopped.
pub fn aggregate(instances: &[Status], settings_unusable: bool) -> IconKind {
    let error = settings_unusable
        || instances.iter().any(|s| {
            s.hold == Some(Hold::TargetChanged)
                || s.previous == Previous::Unconfirmed
                || (s.hold != Some(Hold::Removed)
                    && matches!(s.snapshot.state, ServerState::Error(_)))
        });
    if error {
        return IconKind::Error;
    }
    let state = |s: &Status| s.snapshot.state.clone();
    if instances.iter().any(|s| {
        s.previous == Previous::Stopping
            || matches!(state(s), ServerState::Starting | ServerState::Stopping)
    }) {
        return IconKind::Starting;
    }
    if instances
        .iter()
        .any(|s| s.hold.is_none() && state(s) == ServerState::Running)
    {
        return IconKind::Running;
    }
    IconKind::Stopped
}

/// How many instances are configured (removed ones not counted), running, and in error.
pub fn counts(instances: &[Status]) -> (usize, usize, usize) {
    let configured: Vec<&Status> = instances
        .iter()
        .filter(|s| s.hold != Some(Hold::Removed))
        .collect();
    let running = configured
        .iter()
        .filter(|s| s.snapshot.state == ServerState::Running)
        .count();
    let errors = configured
        .iter()
        .filter(|s| {
            s.hold == Some(Hold::TargetChanged)
                || s.previous == Previous::Unconfirmed
                || matches!(s.snapshot.state, ServerState::Error(_))
        })
        .count();
    (configured.len(), running, errors)
}

/// An instance's settings or hold, in a line (the menu's note, and the settings dialog's).
pub fn instance_note(lang: Lang, status: &Status) -> String {
    if let Some(reason) = status.deletion_block {
        return t(lang, deletion_key(reason));
    }
    match (status.hold, status.previous) {
        (Some(Hold::TargetChanged), _) => t(lang, Key::NoteTargetChanged),
        (Some(Hold::Removed), _) => t(lang, Key::NoteRemoved),
        (None, Previous::Unconfirmed) => t(lang, Key::NotePreviousUnconfirmed),
        (None, Previous::Stopping) => t(lang, Key::NotePreviousStopping),
        // Its own warning, ahead of the general one: the Host names it was started with are the
        // ones that still let clients in.
        (None, Previous::Ended) if status.hosts_changed => t(lang, Key::NoteHostsChanged),
        (None, Previous::Ended) if status.restart_needed => t(lang, Key::NoteRestartNeeded),
        // Starting, stopping, or a report of an earlier start (Slice 2C-3, review round 1): what
        // runs is not known, so neither "applied" nor "changed" is said.
        (None, Previous::Ended) if status.applied == AppliedSettings::Unconfirmed => {
            t(lang, Key::NoteAppliedUnconfirmed)
        }
        (None, Previous::Ended) => match status.regeneration {
            Some(crate::manager::RegenerationStatus::Running) => t(lang, Key::RegenerateWorking),
            Some(crate::manager::RegenerationStatus::AwaitingExit) => {
                t(lang, Key::RegenerateAwaitingExit)
            }
            // Recovery is a transient notice while stopped. Once Start is accepted and the
            // instance leaves Stopped, normal state and configuration warnings take precedence.
            Some(crate::manager::RegenerationStatus::Recovered)
                if status.snapshot.state == ServerState::Stopped =>
            {
                t(lang, Key::RegenerateRecovered)
            }
            Some(crate::manager::RegenerationStatus::Recovered) | None => t(lang, Key::NoteInForce),
        },
    }
}

/// All instances in a line: none configured, or how many run (and need attention).
pub fn summary_text(lang: Lang, instances: &[Status]) -> String {
    let (configured, running, errors) = counts(instances);
    if configured == 0 && instances.is_empty() {
        t(lang, Key::NoInstances)
    } else if errors > 0 {
        fill(
            lang,
            Key::SummaryWithErrors,
            &[
                ("running", &running.to_string()),
                ("configured", &configured.to_string()),
                ("errors", &errors.to_string()),
            ],
        )
    } else {
        fill(
            lang,
            Key::Summary,
            &[
                ("running", &running.to_string()),
                ("configured", &configured.to_string()),
            ],
        )
    }
}

/// What the settings file says, without the operations' failures (the settings dialog's line).
pub fn settings_file_line(lang: Lang, note: &SettingsNote) -> String {
    match note {
        SettingsNote::InForce => t(lang, Key::SettingsInForce),
        // Slice 2C-4, review round 1 (S2C4-04): a save whose result is not known.
        SettingsNote::Invalid { code, .. } if code == crate::controller::SAVE_UNKNOWN => {
            t(lang, Key::SettingsSaveUnknown)
        }
        SettingsNote::Invalid { code, .. } if code == "settings_v1_needs_update" => {
            t(lang, Key::SettingsLegacy)
        }
        SettingsNote::Invalid { kept: true, .. } => t(lang, Key::SettingsInvalid),
        SettingsNote::Invalid { kept: false, .. } => t(lang, Key::SettingsInvalidNothing),
    }
}

fn instance_view(status: &Status, inputs: &Inputs, lang: Lang, usable: bool) -> InstanceView {
    let live = inputs.live();
    let state = &status.snapshot.state;
    let word = instance_word(lang, status);
    // The port of the very start reported running, and only that (Slice 2C-3, review round 2): a
    // report of another start than the record's is not shown, nor copied, as what runs; the saved
    // endpoint is then offered for what it is.
    let running_port = match (state, &status.applied, status.snapshot.port) {
        (ServerState::Running, AppliedSettings::Confirmed(_), Some(port)) => Some(port),
        _ => None,
    };
    let address = match running_port {
        Some(port) => fill(lang, Key::AddressRunning, &[("port", &port.to_string())]),
        None => fill(
            lang,
            Key::AddressPlanned,
            &[("port", &status.saved.listen_port.to_string())],
        ),
    };
    // Not known in any state: while a server runs it is not known either, and that is said.
    let vault = match (&status.snapshot.vault, state) {
        (VaultStatus::Refused(code), _) => fill(lang, Key::VaultRefused, &[("code", code)]),
        (VaultStatus::Unknown, ServerState::Running | ServerState::Starting) => {
            t(lang, Key::VaultUnknown)
        }
        (VaultStatus::Unknown, _) => t(lang, Key::VaultNotChecked),
    };
    let note = instance_note(lang, status);
    let (endpoint, copy_endpoint_label) = match running_port {
        Some(port) => {
            let endpoint = settings::endpoint(port);
            let label = fill(lang, Key::CopyEndpointRunning, &[("endpoint", &endpoint)]);
            (endpoint, label)
        }
        None => {
            let endpoint = status.saved.endpoint();
            let label = fill(lang, Key::CopyEndpointSaved, &[("endpoint", &endpoint)]);
            (endpoint, label)
        }
    };
    let startable = live
        && usable
        && status.deletion_block.is_none()
        && !matches!(
            status.regeneration,
            Some(
                crate::manager::RegenerationStatus::Running
                    | crate::manager::RegenerationStatus::AwaitingExit
            )
        )
        && status.hold.is_none()
        && status.previous == Previous::Ended;
    InstanceView {
        id: status.id.clone(),
        label: fill(
            lang,
            Key::InstanceLabel,
            &[("name", &status.saved.name), ("state", &word)],
        ),
        status: fill(lang, Key::StatusLine, &[("state", &word)]),
        address,
        vault,
        note,
        instance_id: fill(lang, Key::InstanceIdLine, &[("id", &status.id)]),
        start_label: t(
            lang,
            if matches!(state, ServerState::Error(_)) {
                Key::InstanceStartRetry
            } else {
                Key::InstanceStart
            },
        ),
        start: startable && matches!(state, ServerState::Stopped | ServerState::Error(_)),
        // A pending restart after a crash can be cancelled too.
        stop: live
            && status.hold != Some(Hold::Removed)
            && matches!(
                state,
                ServerState::Running
                    | ServerState::Starting
                    | ServerState::Error(ErrorKind::Crashed {
                        will_restart: true,
                        ..
                    })
            ),
        // Only a server that runs is restarted: a stopped one or one in error is started instead.
        restart: startable && *state == ServerState::Running,
        server_autostart: status.saved.server_autostart,
        copy_endpoint_label,
        endpoint,
        token_file: inputs
            .app_dir
            .join("mcp")
            .join("instances")
            .join(&status.id)
            .join("http-token")
            .to_string_lossy()
            .into_owned(),
        copy: live,
    }
}

pub fn view(inputs: &Inputs, lang: Lang) -> View {
    let live = inputs.live();
    let settings_usable = !matches!(inputs.settings_note, SettingsNote::Invalid { .. });
    let usable = settings_usable && !inputs.deletions_unavailable;
    let instances: Vec<InstanceView> = inputs
        .instances
        .iter()
        .map(|status| instance_view(status, inputs, lang, usable))
        .collect();
    let summary = summary_text(lang, &inputs.instances);
    let (autostart_note, mismatch) =
        autostart_note(lang, inputs.autostart_setting, inputs.autostart);
    let failed = |error: OpError| {
        fill(
            lang,
            Key::LastOperationFailed,
            &[("error", &t(lang, op_error_key(error)))],
        )
    };
    let mut settings_note = match (&inputs.last_error, &inputs.settings_note) {
        (Some(error), _) => failed(*error),
        // A failed copy never hides the state of the file or a failed operation.
        (None, SettingsNote::InForce) if inputs.copy_failed => failed(OpError::CopyFailed),
        (None, note) => settings_file_line(lang, note),
    };
    if inputs.deletions_unavailable {
        settings_note = format!("{settings_note} / {}", t(lang, Key::DeletionUnavailable));
    }
    let tooltip = limited(if inputs.quitting {
        t(lang, Key::TooltipQuitting)
    } else if inputs.deletions_unavailable {
        fill(
            lang,
            Key::Tooltip,
            &[("state", &t(lang, Key::DeletionUnavailable))],
        )
    } else if !settings_usable {
        fill(
            lang,
            Key::Tooltip,
            &[("state", &t(lang, Key::ErrorSettingsInvalid))],
        )
    } else {
        fill(lang, Key::Tooltip, &[("state", &summary)])
    });
    let startable_any = instances.iter().any(|i| i.start);
    let stoppable_any = instances.iter().any(|i| i.stop);
    View {
        icon: aggregate(&inputs.instances, !usable),
        tooltip,
        title: t(lang, Key::Title),
        summary,
        instances,
        start_all: live && startable_any,
        stop_all: live && stoppable_any,
        autostart_checked: inputs.autostart_setting,
        autostart_enabled: live,
        autostart_note,
        repair_enabled: live && mismatch,
        settings_note,
        open_settings: live,
        reload: live,
        open_logs: live,
        quit: live,
        // While the dialog is shown this item only brings it to the front; while it is asked for
        // or closing there is no window to bring, and nothing to do.
        settings_dialog: !inputs.quitting && inputs.dialog != DialogShown::Pending,
        settings_dialog_label: t(
            lang,
            if inputs.dialog == DialogShown::None {
                Key::SettingsDialogMenu
            } else {
                Key::SettingsDialogShown
            },
        ),
    }
}

/// A text as a Win32 menu item shows it literally: `&` marks a mnemonic there, so every `&` of a
/// text that is not the catalog's own (an instance's name, a path, a state line built from them)
/// is doubled. Applied only where a text is handed to the menu, never stored in a view or a file.
pub fn menu_label(text: &str) -> String {
    text.replace('&', "&&")
}

/// What a click on one of the tray's own items asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    StartAll,
    StopAll,
    ToggleAutostart,
    RepairAutostart,
    OpenSettings,
    Reload,
    OpenLogs,
    Quit,
    /// Show the settings dialog (Slice 2C-2), or bring it to the front while it is shown.
    OpenSettingsDialog,
}

pub const ACTION_IDS: [(&str, Action); 9] = [
    ("start_all", Action::StartAll),
    ("stop_all", Action::StopAll),
    ("autostart", Action::ToggleAutostart),
    ("repair_autostart", Action::RepairAutostart),
    ("open_settings", Action::OpenSettings),
    ("reload", Action::Reload),
    ("open_logs", Action::OpenLogs),
    ("quit", Action::Quit),
    ("settings_dialog", Action::OpenSettingsDialog),
];

pub fn action_for_id(id: &str) -> Option<Action> {
    ACTION_IDS
        .iter()
        .find(|(name, _)| *name == id)
        .map(|(_, action)| *action)
}

/// What a click on one of an instance's items asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceOp {
    Start,
    Stop,
    Restart,
    CopyEndpoint,
    CopyId,
    CopyTokenFile,
}

const INSTANCE_OPS: [(&str, InstanceOp); 6] = [
    ("start", InstanceOp::Start),
    ("stop", InstanceOp::Stop),
    ("restart", InstanceOp::Restart),
    ("copy_endpoint", InstanceOp::CopyEndpoint),
    ("copy_id", InstanceOp::CopyId),
    ("copy_token_file", InstanceOp::CopyTokenFile),
];

/// The id of an instance's item in the menu built as number `build`.
pub fn instance_item_id(build: u64, op: InstanceOp, id: &str) -> String {
    let name = INSTANCE_OPS
        .iter()
        .find(|(_, known)| *known == op)
        .map(|(name, _)| *name)
        .unwrap_or("none");
    format!("i:{build}:{name}:{id}")
}

/// What a menu id names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTarget {
    Tray(Action),
    Instance {
        build: u64,
        op: InstanceOp,
        id: String,
    },
}

/// Reads a menu id. Anything that is not exactly one of the forms above is `None`.
pub fn menu_target(text: &str) -> Option<MenuTarget> {
    if let Some(action) = action_for_id(text) {
        return Some(MenuTarget::Tray(action));
    }
    let mut parts = text.splitn(4, ':');
    let (Some("i"), Some(build), Some(op), Some(id)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let build = (!build.is_empty() && build.bytes().all(|b| b.is_ascii_digit()))
        .then(|| build.parse().ok())
        .flatten()?;
    let op = INSTANCE_OPS
        .iter()
        .find(|(name, _)| *name == op)
        .map(|(_, op)| *op)?;
    settings::is_instance_id(id).then(|| MenuTarget::Instance {
        build,
        op,
        id: id.to_owned(),
    })
}

/// What a click asks for, given the menu now shown (`build`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    Tray(Action),
    Instance(String, InstanceOp),
    /// An item of a menu that has since been rebuilt: ignored, whatever it names.
    Stale,
    /// Not an id of any menu.
    Unknown,
}

pub fn click(text: &str, build: u64) -> Click {
    match menu_target(text) {
        Some(MenuTarget::Tray(action)) => Click::Tray(action),
        Some(MenuTarget::Instance {
            build: made,
            op,
            id,
        }) if made == build => Click::Instance(id, op),
        Some(MenuTarget::Instance { .. }) => Click::Stale,
        None => Click::Unknown,
    }
}

#[cfg(test)]
mod tests;
