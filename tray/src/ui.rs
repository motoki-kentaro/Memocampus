//! The tray icon, its menu and the Win32 message loop (Issue #67, Slice 2; Issue #105, Slice 2B).
//!
//! Threads:
//! - the UI thread (this one) owns the hidden window, the `TrayIcon`, the menu, the message loop and
//!   the instance manager (`manager`). It does nothing that can block: it applies a `View`, sends a
//!   command to a supervisor (a channel message) and copies a line of text to the clipboard;
//! - one supervisor thread per MCP instance starts, stops and watches that instance's server
//!   (Slice 1, reused as it is); a slow stop or a back-off holds up only its own instance;
//! - an operations thread does the file and registry work (`controller`);
//! - a short-lived thread performs the quit's waiting (`quit`): every supervisor's stop, side by
//!   side and bounded, and the end of whatever the operations thread had already accepted. The UI
//!   thread never joins or waits for either.
//!
//! Everything reaches the UI thread as a `Msg` through a channel plus one `PostMessageW` to the
//! hidden window. The window (not the thread) is the target on purpose: a thread message posted
//! while a menu is open is lost in the menu's modal loop, a window message is not. A menu click
//! changes nothing on screen by itself: the new state is drawn when a supervisor reports it.
//!
//! The menu is rebuilt only when the instances change (added, removed, renamed, reordered); its
//! items are otherwise updated in place. Each build has a number carried by its instance items' ids,
//! so a click on an item of an earlier build is ignored, as is one for an instance that is gone.
//!
//! The menu's lifetime (review round 1, F-08). `tray-icon` shows the menu with `TrackPopupMenu`
//! owned by the icon's own window, on this thread: a modal loop that keeps dispatching this
//! thread's messages, ours included, while the menu is open. Windows sends that owner
//! `WM_ENTERMENULOOP` and `WM_EXITMENULOOP` around the loop; the tray subclasses the icon's window
//! (`SetWindowSubclass`, beside `muda`'s own subclass) to see them. While a menu is open:
//! - the menu is never rebuilt (that would destroy the handles the loop uses): a rebuild that is
//!   due is deferred, and done once after the loop ended, for the latest state only. The items of
//!   the open menu are still updated in place, and every click is checked against the manager's
//!   state when it arrives, never against what the menu showed;
//! - the quit closes the menu (`EndMenu`) before the icon goes.
//!
//! The deferred work runs two posted messages after the loop ended, behind the click command the
//! loop may have posted, so a click on the menu that is being replaced still finds it. The menu it
//! replaces is kept until the next rebuild (never one at a time when a menu is open), then
//! dropped: one at most.
//!
//! Quitting, in order: no operation is accepted (the wake gate refuses clicks; the operations queue
//! is closed); every supervisor is asked to stop its server and end, all at once; a helper thread
//! waits for them together (until `SUPERVISORS_WAIT` at most) and for the operations thread; their
//! reports keep arriving and are shown meanwhile; then the gate closes (nothing can post any more),
//! the icon goes and the window is destroyed. Whatever might still run when the process ends is
//! ended by its job object.
//!
//! The settings dialog (Issue #105, Slice 2C-2; its window in `dialog`, its phases in
//! `uiflow::DialogFlow`). Modeless, in this thread's own message loop (`IsDialogMessageW`), owned by
//! the hidden window; modal for the user:
//! - from the moment a request to show it is accepted until its window is seen destroyed, every
//!   user operation (each instance's items, Start / Stop All, the logon toggle and repair, the
//!   settings file, reload, logs, the copies, Quit, another dialog) is shown disabled and is
//!   **refused when it is handled** (`Ui::refused_for_dialog`), whatever menu, build or script it
//!   came from. What is not a user operation goes on: the supervisors' reports, crash restarts,
//!   the controller's reports, `Msg::Quit`, `WM_CLOSE` and the session's end;
//! - it is made only once no menu loop runs (after `on_menu_closed`, like a deferred rebuild) and
//!   once every operation the operations thread accepted before has finished: nothing accepted is
//!   interrupted, and nothing is accepted while it is shown;
//! - the UI decides under its borrow, and the window is made, destroyed and raised by posted
//!   messages handled outside it (`WM_DIALOG_*`), because Windows calls the dialog procedure from
//!   inside those calls. The procedure borrows nothing and only posts back, with the dialog's
//!   generation, so an event of an earlier dialog never changes a later one. A message that finds
//!   the UI borrowed is posted again, never dropped (`with_ui`, `post_again`; `WM_WAKE` too);
//! - the quit drops a waiting request, destroys a shown dialog (posted, so the supervisors' stop
//!   is not held up), and `finish_now` destroys whatever is left before the window goes. The quit's
//!   contract (the menu wait, the abandon, its exit codes) is unchanged;
//! - what it shows (Slice 2C-3, read only) is a snapshot the UI makes under its borrow from what it
//!   owns (`Ui::dialog_snapshot`: the manager's instances and the settings their servers were
//!   started with, the settings file's state, the operations thread's), offered to the dialog of
//!   the open generation whenever the view is refreshed (`Ui::offer_dialog`) and put on its window
//!   by a posted notice outside the borrow (`WM_DIALOG_REFRESH`), or by the watch timer if that
//!   notice is lost. It is withdrawn while the dialog closes. Nothing the dialog does reaches the
//!   manager, the controller or a supervisor.
//!
//! Notifications are reasons to look, not proof (Slice 2C-2, review round 1). A posted message can
//! be refused or lost, so nothing here depends on one arriving:
//! - what is real is read where it is kept: whether the dialog's window of a generation exists and
//!   what became of its creation (`dialog::seen`), how the operations thread ended (`done`), the
//!   quit's report (in the channel). `Ui::reconcile_dialog` puts `DialogFlow` in line with it
//!   before and after every message the UI handles, and before every operation;
//! - a watch timer (`WATCH_TIMER`, every `WATCH_INTERVAL_MS`) runs while the dialog is asked for,
//!   shown or closing, and while the quit runs: it drains the channel and reconciles without any
//!   other message, so a lost wake-up or report never leaves the dialog, the operations or the quit
//!   waiting. Its `SetTimer` may fail: it is tried again at the next change, and the quit has a
//!   second way that needs no timer (the quit thread wakes the window again until the gate closes);
//! - the operations thread says when it ended, whatever the way (`Msg::ControllerEnded`, sent by a
//!   guard dropped at its end), and the start of that thread (the first run, the first reading)
//!   counts as an operation the dialog waits for;
//! - operations stay refused while a window of the dialog exists, whatever was reported.
//!
//! The borrow contract. The UI state is a `RefCell`: a message that arrives while it is borrowed
//! (sent to the window by a call made inside a handler) cannot be handled then. So no handler that
//! holds the borrow ever enters a nested modal loop (`TrackPopupMenu`, `MessageBox`, `DialogBox`, a
//! wait that pumps messages): the menu is shown by `tray-icon` outside our borrow, the self-test's
//! menu outside it too, and the dialog is modeless. A message that finds the borrow taken anyway is
//! not posted again at once (in a nested loop that would spin the CPU, flood the queue and starve
//! `WM_TIMER`, and with it the quit's deadlines): it is kept (once) and posted when the outermost
//! borrow ends (`with_ui`). Timer messages that find it taken are dropped: their timers repeat.
//!
//! No console appears at any point: this is a GUI-subsystem program, the servers are started with
//! `DETACHED_PROCESS` (Slice 1), and files and folders are opened through `ShellExecuteW`, never
//! through a shell.

use crate::admin::{
    AdminOp, AdminOutcome, AdminReport, AdminRequest, AdminResult, AdminTracker, CancelToken,
    ControllerEnd as AdminControllerEnd, Delivery, NotStarted, Unknown,
};
use crate::adminproc::{exe_beside, ProcessAdmin};
use crate::autostart::WinRegistry;
use crate::controller::{
    Controller, ControllerState, DeleteOutcome, DeleteReport, DeleteRequest, Opener, SaveRequest,
};
use crate::dialog::{
    self, AdminAction, AdminSelection, EVENT_ADMIN, EVENT_CLOSE, EVENT_CREATED,
    EVENT_CREATE_FAILED, EVENT_DESTROYED, EVENT_SAVE, EVENT_SELECTION, WM_DIALOG_EVENT,
};
use crate::dialog_model::{
    self, AdminView, ApprovalView, ControllerHealth, DialogSnapshot, EditSource, SaveView,
};
use crate::fault::{self, Fault};
use crate::i18n::{t, Key, Lang};
use crate::manager::{finish_all, Incarnation, InstanceManager, Spawner, Status, SUPERVISORS_WAIT};
use crate::quit::{
    await_quit, close_operations, ended_receiver, serve, ControllerExit, Op, QuitReport,
    ReportReceipt,
};
use crate::render::{Drawing, Renderer, Timer, TrayPort};
use crate::settings::{self, Settings};
use crate::state::{RestartPolicy, ServerState, Snapshot};
use crate::supervisor::{SpecSource, Supervisor, Timings};
use crate::uiflow::{
    controller_step, DialogCreated, DialogFix, DialogFlow, DialogPhase, DialogQuit, DialogRequest,
    DialogSeen, MenuCloseWatch, MenuStage, QuitGate, QuitStep,
};
use crate::view::{
    click, icon_rgba, instance_item_id, menu_label, view, Action, Click, IconKind, Inputs,
    InstanceOp, InstanceView, SettingsNote, View, ICON_SIZE,
};
use crate::wake::{Gate, Kind, Poster};
use crate::winproc::WinLauncher;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tray_icon::menu::{
    CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES,
    INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW, Shell_NotifyIconW,
    NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos,
    GetMessageW, IsDialogMessageW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SendMessageW, SetTimer, TrackPopupMenu, TranslateMessage, MSG,
    SW_SHOWNORMAL, TPM_RETURNCMD, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ENDSESSION,
    WM_ENTERMENULOOP, WM_EXITMENULOOP, WM_KEYDOWN, WM_NCDESTROY, WM_QUERYENDSESSION, WM_TIMER,
    WNDCLASSEXW, WS_OVERLAPPED,
};

const WM_WAKE: u32 = WM_APP + 1;
/// Posted after a menu's modal loop ended; `wparam` counts the hops (see the module notes).
const WM_MENU_CLOSED: u32 = WM_APP + 2;
/// Self-test: open the current menu through `TrackPopupMenu`, as a click on the icon does.
const WM_PROBE_MENU: u32 = WM_APP + 3;
/// The settings dialog (Slice 2C-2). Each carries the dialog's generation in `wparam`, and each is
/// handled outside the UI's borrow, because what it calls makes Windows call the dialog procedure:
/// make the dialog once the UI says it is still due (`Ui::dialog_create_due`), destroy it, bring it
/// to the front. (`dialog::WM_DIALOG_EVENT` is the dialog's report to the UI.)
const WM_DIALOG_CREATE: u32 = WM_APP + 4;
const WM_DIALOG_DESTROY: u32 = WM_APP + 5;
const WM_DIALOG_FRONT: u32 = WM_APP + 6;
/// Slice 2C-3: a new snapshot was offered to the dialog of the generation in `wparam`; it is put
/// on that window (only that one) outside the UI's borrow (`dialog::sync`). A lost notice is made
/// up for by the watch timer, which syncs too. (`WM_APP + 7` is `dialog::WM_DIALOG_EVENT`.)
const WM_DIALOG_REFRESH: u32 = WM_APP + 8;
/// The id of the tray's subclass of the icon's window (muda's own ids are 200 and 202).
const MENU_LOOP_SUBCLASS_ID: usize = 0x4D43;
/// Where the menu's modal loop is (`uiflow::MenuStage` as a number): set by the icon window's
/// subclass, read by the UI and the self-test.
static MENU_STAGE: AtomicU8 = AtomicU8::new(MenuStage::Closed as u8);
/// Our subclass is on the icon's window: removed exactly once, by `Ui::finish` or at the window's
/// `WM_NCDESTROY`, whichever comes first.
static SUBCLASSED: AtomicBool = AtomicBool::new(false);
/// How long the quit waits for an open menu to close before it ends the process as it is.
const MENU_CLOSE_TIMER: usize = 3;
const MENU_CLOSE_WAIT_MS: u32 = 3000;
/// The watch timer (review round 1): while the dialog is not closed, and while the quit runs, the
/// channel is drained and the dialog reconciled this often, whatever was or was not posted. A
/// `WM_TIMER` is made only when no posted message waits, so a tick also tells that nothing posted
/// is still on its way.
const WATCH_TIMER: usize = 4;
const WATCH_INTERVAL_MS: u32 = 500;
/// After its report, the quit thread wakes the window again at this interval, until the gate closes
/// (the UI finished or gave up) or `QUIT_NUDGES` were made: a lost wake-up never holds the quit.
const QUIT_NUDGE_INTERVAL: Duration = Duration::from_millis(250);
const QUIT_NUDGES: u32 = 40;
/// The watch over a menu loop's end (review round 2, R2-F1): set on our window by the icon window's
/// subclass when a loop ends, killed once that end is handled. While the loop's end is not handled
/// (its hops lost), it settles it (`uiflow::MenuCloseWatch`).
const MENU_WATCH_TIMER: usize = 5;
const MENU_WATCH_INTERVAL_MS: u32 = 500;
/// Slice 2C-4: the quit's last step found the dialog's file picker open and asked it to close; if
/// it has not returned within this bound, the process ends as an incomplete quit.
const PICKER_WAIT_TIMER: usize = 6;
/// The tick of that wait (its Cancel asked again), and the wait of a normal quit, counted from the
/// quit's beginning (side by side with the supervisors' `SUPERVISORS_WAIT` and the operations
/// thread's `CONTROLLER_WAIT`, so never beyond them). The session's end waits within its own
/// `SESSION_END_WAIT` instead.
const PICKER_RETRY_MS: u32 = 250;
const PICKER_WAIT: Duration = Duration::from_secs(5);
/// The latest loop's end: its notice could not be posted; its watch timer could not be set. Both
/// together: nothing can confirm that end, and a dialog request waiting for it is dropped.
static MENU_HOP_FAILED: AtomicBool = AtomicBool::new(false);
static MENU_WATCH_FAILED: AtomicBool = AtomicBool::new(false);
/// How often a lost menu notice was made up for (the self-test reads it).
static MENU_RECOVERIES: AtomicU64 = AtomicU64::new(0);

fn menu_stage() -> MenuStage {
    MenuStage::from_u8(MENU_STAGE.load(Ordering::SeqCst))
}

fn set_menu_stage(stage: MenuStage) {
    MENU_STAGE.store(stage as u8, Ordering::SeqCst);
}

/// Whether a menu loop runs now (the self-test's view of it).
fn menu_open() -> bool {
    menu_stage() == MenuStage::Open
}
/// How many menu loops began and ended (the self-test reads them).
static MENU_LOOPS_ENTERED: AtomicU64 = AtomicU64::new(0);
static MENU_LOOPS_EXITED: AtomicU64 = AtomicU64::new(0);
/// After a failed draw: try again at this interval. `RETRY_MAX` counts the retries after the first
/// attempt (so `RETRY_MAX + 1` draws at most), then it waits for a new state or a new taskbar.
const RETRY_TIMER: usize = 1;
const RETRY_INTERVAL_MS: u32 = 500;
const RETRY_MAX: u8 = 6;
/// After the shell announces a new taskbar: draw the latest state once more a little later, because
/// the icon's own window may re-add its (older) copy after ours has already drawn.
const SETTLE_TIMER: usize = 2;
const SETTLE_DELAY_MS: u32 = 600;
/// The window message the shell broadcasts when the taskbar is created (again).
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Windows gives a GUI program a few seconds at logoff; the wait for a graceful stop is bounded
/// well inside that. Whatever is left is ended by the job objects when the process exits.
const SESSION_END_WAIT: Duration = Duration::from_millis(2500);
/// How long a normal quit waits for all supervisors together: longer than one supervisor's own
/// bound (a graceful stop, then at most the forced end: 8 s + 3 s), and the same whatever the number
/// of instances, since they stop side by side.
/// The exit code of a quit that did not finish cleanly (a supervisor or the operations thread did
/// not end normally), in the tray and in the headless host alike. 0 stays "everything ended in
/// order".
pub const EXIT_QUIT_INCOMPLETE: i32 = 7;

/// A message for the UI thread.
pub enum Msg {
    /// A supervisor's state report.
    Instance {
        id: String,
        incarnation: Incarnation,
        snapshot: Snapshot,
    },
    /// A state of the operations thread, and how many operations it had finished when it published
    /// it (each operation is followed by exactly one publication, after the first one at its start).
    Controller(ControllerState, u64),
    /// The operations thread ended, however (sent by a guard dropped at its end, after it said how
    /// on `done`; also when it could not be started). Not a user operation: delivered while quitting.
    ControllerEnded,
    Menu(String),
    Act(Action),
    /// For the self-test: an instance's operation, as a click on its current menu item sends it.
    InstanceAct(String, InstanceOp),
    /// A quit asked for by the tray itself (`--run-seconds`, the self-test), never by a click: the
    /// menu's Quit is `Action::Quit` and is a user operation (refused while the settings dialog is
    /// shown); this one, like `WM_CLOSE` and the session's end, is always carried out.
    Quit,
    /// The quit thread is finished: how the supervisors and the operations thread ended.
    QuitDone(QuitReport),
    /// For the self-test: report whether the icon is in the notification area, then simulate the
    /// shell restarting and report again.
    Probe,
    /// For the self-test: remove the icon from the notification area the way a shell failure would
    /// (`NIM_DELETE`), without telling the tray's own bookkeeping.
    InjectIconLoss,
    /// For the self-test: what the shell broadcasts when the taskbar is created again.
    SimulateTaskbarCreated,
    /// For the self-test: report whether the icon is in the notification area now.
    ProbeRect,
    /// For the self-test: open the current menu as a click on the icon does.
    OpenMenuProbe,
    /// For the self-test: close the open menu.
    CloseMenuProbe,
    /// For the self-test: send this message to our own window from inside a UI handler (while the
    /// UI is borrowed), then try an operation in the same handler (review round 2, R2-F3).
    SendWhileBusy(u32, WPARAM, LPARAM),
    /// For the self-test (Slice 2C-3, review round 1): the operations thread ends while the
    /// settings dialog is shown, which no user operation can bring about (they are refused then):
    /// `true` by a panic in a reload handed to it here, `false` by closing its queue (as the quit
    /// does), so it ends in order.
    EndOperationsProbe(bool),
    /// Inject a correlated late answer into the real administration settlement path (self-test only).
    SelfTestAdminReport(AdminReport),
}

impl Kind for Msg {
    /// What a person or a script asks for. Once the tray is quitting none of it is delivered.
    fn is_operation(&self) -> bool {
        matches!(
            self,
            Msg::Menu(_)
                | Msg::Act(_)
                | Msg::InstanceAct(..)
                | Msg::Probe
                | Msg::InjectIconLoss
                | Msg::SimulateTaskbarCreated
                | Msg::ProbeRect
                | Msg::OpenMenuProbe
                | Msg::CloseMenuProbe
                | Msg::SendWhileBusy(..)
                | Msg::EndOperationsProbe(_)
                | Msg::SelfTestAdminReport(_)
        )
    }
}

type Wake = crate::wake::Wake<Msg>;

/// Posts the wake-up to the hidden window. Only the `Gate` ever calls this, and only while the
/// window is alive (see `wake`).
struct WindowPoster;

impl Poster for WindowPoster {
    fn post(&self, window: usize) {
        if fault::take(Fault::WakeLost) {
            return; // self-test: the wake-up is lost, the message stays in the channel
        }
        // SAFETY: the gate holds the handle only while the window exists, and closes before the
        // window is destroyed; the call posts a message and never waits.
        unsafe { PostMessageW(window as HWND, WM_WAKE, 0, 0) };
    }
}

pub struct UiConfig {
    pub app_dir: PathBuf,
    pub mcp_exe: PathBuf,
    pub mcp_args: Vec<OsString>,
    pub registry: WinRegistry,
    /// A normal start of the product: only then is the first-run registration done.
    pub product: bool,
    pub log: Option<PathBuf>,
    pub run_seconds: Option<u64>,
    pub selftest: bool,
    /// Which self-test runs (with `selftest` only).
    pub scenario: Scenario,
}

/// The self-test's scenarios (`--selftest-scenario`, verification only). The faults they inject
/// are armed by the self-test's own code (`fault`), never from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// The scripted run through the menu's actions (or, with `--run-seconds`, the quit while the
    /// settings dialog is shown).
    Standard,
    /// The operations thread's start is slow and then panics: the dialog asked for meanwhile waits
    /// for it and is shown once it ended, with no other message.
    Start,
    /// An operation's thread panics while the dialog waits for it; then the quit's wake-up is lost
    /// while the watch timer cannot be set.
    Operations,
    /// The notices of a menu loop's end are lost (R2-F1).
    Menu,
    /// The quit's report is never taken: the quit ends as incomplete after its bound (R2-F2).
    Unresponsive,
    /// `WM_CLOSE` arrives while the UI is borrowed (R2-F3).
    CloseWhileBusy,
    /// `WM_ENDSESSION` arrives while the UI is borrowed (R2-F3).
    SessionEndWhileBusy,
    /// The settings dialog's contents (Slice 2C-3): the list, the pages, the keyboard, resizing,
    /// DPI changes, updates while it is shown and their lost notices, its fonts and GDI objects.
    Gui,
    /// The Access tab's publication actions through an isolated stand-in Native Host.
    GuiAdmin,
    /// Quit while a GUI-initiated administration process is still running.
    GuiAdminQuit,
    /// The controller ends while the Access tab's status is in flight.
    GuiAdminEnd,
    /// A grant or revoke completes in the host, but the controller ends before publishing it.
    GuiAdminChangeEnd,
    /// The same end path after a revoke request.
    GuiAdminRevokeEnd,
    /// A queued Save conflicts while a prior status request is in flight; the latest selection is rechecked.
    GuiAdminSaveConflict,
    /// A pending approval confirmation is cleared when the Controller ends before send.
    GuiAdminConfirmEnd,
    /// The Access tab's guards (review round 2): an unfit confirmation, page turns while locked, a
    /// late event of an older generation, an instance that left the saved settings.
    GuiAdminGuards,
    GuiDelete,
    GuiDeleteSessionEnd,
    /// A grant changes the isolated marker, then the stand-in host loses its answer.
    GuiAdminUnknown,
    /// The operations thread ends in order while the dialog is shown (review round 1, S2C3-04).
    ControllerEnd,
    /// It panics while the dialog is shown, and its end notice is lost (S2C3-04).
    ControllerPanic,
    /// The settings dialog's editing and saving (Slice 2C-4).
    Edit,
    /// The tray's own quit while the target's file picker is open (Slice 2C-4).
    EditPickerQuit,
    /// The session's end while the target's file picker is open (Slice 2C-4).
    EditPickerSessionEnd,
    /// The operations thread ends after writing a save and before reporting it (Slice 2C-4).
    EditSavePanic,
    /// The tray's own quit while a file picker is open that cannot be closed (Slice 2C-4).
    EditPickerStuck,
    /// The session's end while a file picker is open that cannot be closed (review round 1).
    EditPickerStuckSessionEnd,
    /// A save written whose result is not known, its thread alive (review round 1, S2C4-04).
    EditSaveUnknown,
}

impl Scenario {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "standard" => Some(Self::Standard),
            "start" => Some(Self::Start),
            "operations" => Some(Self::Operations),
            "menu" => Some(Self::Menu),
            "unresponsive" => Some(Self::Unresponsive),
            "close-while-busy" => Some(Self::CloseWhileBusy),
            "session-end-while-busy" => Some(Self::SessionEndWhileBusy),
            "gui" => Some(Self::Gui),
            "gui-admin" => Some(Self::GuiAdmin),
            "gui-admin-quit" => Some(Self::GuiAdminQuit),
            "gui-admin-end" => Some(Self::GuiAdminEnd),
            "gui-admin-change-end" => Some(Self::GuiAdminChangeEnd),
            "gui-admin-revoke-end" => Some(Self::GuiAdminRevokeEnd),
            "gui-admin-save-conflict" => Some(Self::GuiAdminSaveConflict),
            "gui-admin-confirm-end" => Some(Self::GuiAdminConfirmEnd),
            "gui-admin-guards" => Some(Self::GuiAdminGuards),
            "gui-delete" => Some(Self::GuiDelete),
            "gui-delete-session-end" => Some(Self::GuiDeleteSessionEnd),
            "gui-admin-unknown" => Some(Self::GuiAdminUnknown),
            "controller-end" => Some(Self::ControllerEnd),
            "controller-panic" => Some(Self::ControllerPanic),
            "edit" => Some(Self::Edit),
            "edit-picker-quit" => Some(Self::EditPickerQuit),
            "edit-picker-session-end" => Some(Self::EditPickerSessionEnd),
            "edit-save-panic" => Some(Self::EditSavePanic),
            "edit-picker-stuck" => Some(Self::EditPickerStuck),
            "edit-picker-stuck-session-end" => Some(Self::EditPickerStuckSessionEnd),
            "edit-save-unknown" => Some(Self::EditSaveUnknown),
            _ => None,
        }
    }
}

/// One instance's items in its submenu.
pub struct InstanceItems {
    submenu: Submenu,
    status: MenuItem,
    address: MenuItem,
    vault: MenuItem,
    note: MenuItem,
    id_line: MenuItem,
    start: MenuItem,
    stop: MenuItem,
    restart: MenuItem,
    server_autostart: CheckMenuItem,
    copy_endpoint: MenuItem,
    copy_id: MenuItem,
    copy_token_file: MenuItem,
}

/// The menu items a view changes. Public, with `build_menu`, only for the isolated menu preview
/// (`examples/menu_preview.rs`), which draws this same menu without a tray.
pub struct Items {
    summary: MenuItem,
    instances: Vec<(String, InstanceItems)>,
    start_all: MenuItem,
    stop_all: MenuItem,
    autostart: CheckMenuItem,
    autostart_note: MenuItem,
    repair: MenuItem,
    settings_dialog: MenuItem,
    settings_note: MenuItem,
    open_settings: MenuItem,
    reload: MenuItem,
    open_logs: MenuItem,
    quit: MenuItem,
}

impl Items {
    /// Puts a view's texts, enabled states and check marks on the items. An instance is found by its
    /// id, never by its position.
    pub fn apply(&self, view: &View) {
        self.summary.set_text(menu_label(&view.summary));
        for (id, items) in &self.instances {
            if let Some(instance) = view.instances.iter().find(|i| &i.id == id) {
                items.apply(instance);
            }
        }
        self.start_all.set_enabled(view.start_all);
        self.stop_all.set_enabled(view.stop_all);
        self.autostart.set_checked(view.autostart_checked);
        self.autostart.set_enabled(view.autostart_enabled);
        self.autostart_note
            .set_text(menu_label(&view.autostart_note));
        self.repair.set_enabled(view.repair_enabled);
        self.settings_dialog
            .set_text(menu_label(&view.settings_dialog_label));
        self.settings_dialog.set_enabled(view.settings_dialog);
        self.settings_note.set_text(menu_label(&view.settings_note));
        self.open_settings.set_enabled(view.open_settings);
        self.reload.set_enabled(view.reload);
        self.open_logs.set_enabled(view.open_logs);
        self.quit.set_enabled(view.quit);
    }
}

impl InstanceItems {
    /// Every text here may carry what the user wrote (the name above all): each goes through
    /// `menu_label`.
    fn apply(&self, view: &InstanceView) {
        self.submenu.set_text(menu_label(&view.label));
        self.status.set_text(menu_label(&view.status));
        self.address.set_text(menu_label(&view.address));
        self.vault.set_text(menu_label(&view.vault));
        self.note.set_text(menu_label(&view.note));
        self.id_line.set_text(menu_label(&view.instance_id));
        self.start.set_text(menu_label(&view.start_label));
        self.start.set_enabled(view.start);
        self.stop.set_enabled(view.stop);
        self.restart.set_enabled(view.restart);
        self.server_autostart.set_checked(view.server_autostart);
        self.copy_endpoint
            .set_text(menu_label(&view.copy_endpoint_label));
        self.copy_endpoint.set_enabled(view.copy);
        self.copy_id.set_enabled(view.copy);
        self.copy_token_file.set_enabled(view.copy);
    }
}

/// Makes each instance's supervisor: the real launcher, and an observer that hands the reports to
/// the UI thread with the instance id and the supervisor's incarnation.
struct UiSpawner {
    exe: PathBuf,
    extra_args: Vec<OsString>,
    wake: Wake,
    log: Option<PathBuf>,
}

impl Spawner for UiSpawner {
    fn spawn(&mut self, id: &str, incarnation: Incarnation, source: SpecSource) -> Supervisor {
        let mut launcher = WinLauncher::new(self.exe.clone());
        launcher.extra_args = self.extra_args.clone();
        let (wake, log, owner) = (self.wake.clone(), self.log.clone(), id.to_owned());
        Supervisor::spawn(
            Box::new(launcher),
            source,
            Timings::standard(),
            RestartPolicy::standard(),
            Box::new(move |snapshot| {
                append_log(&log, &snapshot_line(&owner, snapshot));
                wake.send(Msg::Instance {
                    id: owner.clone(),
                    incarnation,
                    snapshot: snapshot.clone(),
                });
            }),
        )
    }
}

/// One state report in the log: fixed words and codes only (never a path or a token).
pub fn snapshot_line(id: &str, snapshot: &Snapshot) -> String {
    format!(
        "state={:?} instance={id} pid={:?} port={:?} vault={:?} restarts={} last_exit={:?}",
        snapshot.state,
        snapshot.pid,
        snapshot.port,
        snapshot.vault,
        snapshot.restarts,
        snapshot.last_exit
    )
}

/// What the self-test reads from the UI thread.
#[derive(Default)]
struct Probes {
    statuses: Mutex<Vec<Status>>,
    controller: Mutex<Option<ControllerState>>,
    render_ok: AtomicBool,
    render_gave_up: AtomicBool,
    /// The outcome of the last icon-loss injection (`ICON_LOSS_*`).
    icon_loss: AtomicU8,
    /// The number of the menu now shown, and how many rebuilds were deferred for an open menu.
    build: AtomicU64,
    deferred: AtomicU64,
    /// The settings dialog's phase (`dialog_phase_code`), the operations refused because of it,
    /// and whether the quit began.
    dialog_phase: AtomicU8,
    refused: AtomicU64,
    quitting: AtomicBool,
    /// The hidden window (the self-test posts stale dialog reports to it).
    window: AtomicUsize,
    /// What a requested dialog waits for now (`WAIT_*`).
    dialog_wait: AtomicU8,
    /// The most recent change request, captured for the GUI lifecycle self-test only.
    admin_request: Mutex<Option<crate::admin::AdminRequest>>,
}

const WAIT_NONE: u8 = 0;
const WAIT_MENU: u8 = 1;
const WAIT_OPERATIONS: u8 = 2;

/// The dialog's phase as a number, for the self-test.
const DIALOG_CLOSED: u8 = 0;
const DIALOG_REQUESTED: u8 = 1;
const DIALOG_OPEN: u8 = 2;
const DIALOG_CLOSING: u8 = 3;

fn dialog_phase_code(phase: DialogPhase) -> u8 {
    match phase {
        DialogPhase::Closed => DIALOG_CLOSED,
        DialogPhase::Requested { .. } => DIALOG_REQUESTED,
        DialogPhase::Open { .. } => DIALOG_OPEN,
        DialogPhase::Closing { .. } => DIALOG_CLOSING,
    }
}

struct Ui {
    hwnd: HWND,
    /// The language of every text, decided once at start from the Windows UI language.
    lang: Lang,
    app_dir: PathBuf,
    rx: Receiver<Msg>,
    wake: Wake,
    tray: Option<TrayIcon>,
    menu: Menu,
    items: Items,
    /// The number of the menu now shown, and the manager's layout it was built for.
    build: u64,
    built_layout: u64,
    /// The menu the last rebuild replaced: kept until the next rebuild (see the module notes).
    retired_menu: Option<Menu>,
    /// A rebuild is due and waits for the open menu to close.
    rebuild_deferred: bool,
    /// The quit's last step: the icon goes only once no menu loop can use its handles.
    quit_gate: QuitGate<QuitReport>,
    /// What was successfully drawn on the icon, apart from what the latest view asks for, and the
    /// bounded retries after a refused draw.
    drawing: Drawing,
    manager: InstanceManager,
    /// To the operations thread. Dropped when the quit begins: nothing new is accepted, and the
    /// thread ends after what it already has.
    ops: Option<Sender<Op>>,
    /// The operations thread reports here how it ended; handed to the quit thread.
    controller_done: Option<Receiver<ControllerExit>>,
    /// How the operations thread ended, when that was seen before the quit (it ended early: a
    /// panic, or it never ran). `Err`: it ended without saying how. Handed on to the quit as it is.
    controller_ended: Option<Result<ControllerExit, ()>>,
    /// Operations handed to the operations thread, and finished by it: the settings dialog is not
    /// shown while one it accepted before the request is still running (Slice 2C-2). The thread's
    /// start (the first run and the first reading) is the first: `ops_sent` starts at 1, and each
    /// report says how many it has finished, the start included.
    ops_sent: u64,
    ops_done: u64,
    /// The settings dialog (Slice 2C-2). Its window's own state is in `dialog`, never here.
    dialog: DialogFlow,
    /// What the dialog waited for when that was last logged (a wait is logged once, not each tick).
    last_wait: Option<(bool, bool)>,
    /// The watch timer is set; its `SetTimer` failed (logged once until it is set again).
    watch_armed: bool,
    watch_failed: bool,
    /// What made the UI drain its channel now (for the log of the quit's report).
    draining: &'static str,
    /// The watch over a menu loop's end whose notice may be lost (R2-F1).
    menu_watch: MenuCloseWatch,
    /// Whether the quit's report was taken (shared with the quit thread's bound, R2-F2).
    quit_receipt: Arc<ReportReceipt>,
    /// Slice 2C-5: set by the quit before the operations queue closes, so an MCP administration
    /// request still queued never starts the Native Host and one that runs is ended at once.
    admin_cancel: CancelToken,
    admin_tracker: AdminTracker,
    admin_selection: Option<AdminSelection>,
    admin_flight: Option<AdminSelection>,
    token_flight: Option<TokenFlight>,
    regeneration_flight: Option<RegenerationFlight>,
    regeneration_restart: Option<RegenerationRestart>,
    admin_state: ApprovalView,
    admin_recheck: bool,
    admin_last: HashMap<String, AdminSlot>,
    admin_dispatch_ack: u64,
    delete_flight: Option<AdminRequest>,
    delete_last: Option<DeleteReport>,
    orphan_recovery_flight: Option<(u64, String)>,
    deleted_ids: HashSet<String>,
    /// The session's end was handled (once only, R2-F3).
    session_ended: bool,
    quit_report: Option<QuitReport>,
    /// The quit waits for the dialog's file picker until then (an absolute time, review round 1).
    picker_deadline: Option<Instant>,
    /// When the quit began (for the log of an incomplete one).
    quit_began: Option<Instant>,
    /// The settings dialog's save handed to the operations thread, waiting for its result (Slice
    /// 2C-4): one at a time.
    saving: Option<InFlight>,
    /// The last save's result, for the dialog of its generation only.
    saved: Option<SaveDone>,
    controller: Option<ControllerState>,
    /// The settings revision last handed to the manager (0: none yet; the controller's start at 1).
    seen_revision: u64,
    started_automatically: bool,
    /// The last copy failed: shown until the next operation, controller report or copy.
    copy_failed: bool,
    quitting: bool,
    log: Option<PathBuf>,
    probes: Arc<Probes>,
    last_view: Option<View>,
}

/// A save of the settings dialog handed to the operations thread (Slice 2C-4): the dialog's
/// generation, the request's id, and whether the dialog closes once it took (OK).
struct TokenFlight {
    context: dialog::ConnectContext,
    action: dialog::ConnectAction,
    result: Receiver<crate::connect::TokenOutcome>,
}

struct RegenerationFlight {
    selection: AdminSelection,
    result: Receiver<crate::connect::RegenerationCompletion>,
}

struct RegenerationRestart {
    selection: AdminSelection,
    incarnation: Incarnation,
    previous_seq: u64,
    previous_launch_number: u64,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InFlight {
    generation: u64,
    id: u64,
    close_after: bool,
}

/// What became of a save, for the dialog of `generation` (and no other).
#[derive(Debug, Clone, PartialEq, Eq)]
struct SaveDone {
    generation: u64,
    view: SaveView,
}

#[derive(Debug, Clone)]
struct AdminRecord {
    report: AdminReport,
    saved_target: Option<String>,
}

impl AdminRecord {
    fn id(&self) -> u64 {
        self.report.request.id
    }
}

/// Whether an administration report is settled (`Final`) or a placeholder recorded when the
/// controller ended before a sent request's own outcome arrived (`Provisional`, R3-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminReportKind {
    Final,
    Provisional,
}

/// What is kept of one instance's administration results (review round 2, R2-03; round 3, R3-01):
/// the newest settled result of a request that may have changed something
/// (`AdminOutcome::may_have_changed`: every outcome but a `NotStarted`, a `Rejected` and a
/// `Status`), the newest attempt after it that changed nothing, and any unsettled provisional
/// `Unknown(ControllerEnded)` kept separately until the same request's late answer settles it so
/// it never discards a prior important result.
#[derive(Debug, Clone, Default)]
struct AdminSlot {
    changed: Option<AdminRecord>,
    attempt: Option<AdminRecord>,
    provisional: Option<AdminRecord>,
}

impl AdminSlot {
    /// The newest request any slot entry holds (to order what is dropped first).
    fn newest(&self) -> u64 {
        [&self.changed, &self.attempt, &self.provisional]
            .into_iter()
            .flatten()
            .map(AdminRecord::id)
            .max()
            .unwrap_or(0)
    }

    /// It holds a result whose effects are not all known to be done (R2-02, R3-01: a provisional
    /// `Unknown`, or a settled `Unknown`, `Partial` or `Failed`): dropped last.
    fn unresolved(&self) -> bool {
        self.provisional.is_some()
            || self.changed.as_ref().is_some_and(|record| {
                !matches!(
                    record.report.outcome,
                    AdminOutcome::Answered(
                        AdminResult::Approved { .. }
                            | AdminResult::Withdrawn { .. }
                            | AdminResult::Forgotten { .. }
                    )
                )
            })
    }

    /// What the dialog shows: an unsettled provisional `Unknown` while its late answer is pending,
    /// otherwise the settled result that may have changed something (or the newest attempt if
    /// none), together with any strictly newer non-changing attempt beside it.
    fn shown(&self) -> (Option<&AdminRecord>, Option<&AdminRecord>) {
        if let Some(provisional) = &self.provisional {
            (
                Some(provisional),
                self.attempt
                    .as_ref()
                    .filter(|attempt| attempt.id() > provisional.id()),
            )
        } else {
            match (&self.changed, &self.attempt) {
                (Some(changed), attempt) => (
                    Some(changed),
                    attempt.as_ref().filter(|a| a.id() > changed.id()),
                ),
                (None, attempt) => (attempt.as_ref(), None),
            }
        }
    }
}

/// How many instances' results are kept (R2-02): twice the instances a settings file may hold.
/// Never reached by dropping the results of an instance in `protected` (the instances of the
/// settings in force, those the manager still lists, and the one asked about or selected), nor
/// that of the instance just recorded: when nothing else can go, the map stays above the limit,
/// by at most those instances' count, until they leave the settings and the manager.
const ADMIN_REPORT_LIMIT: usize = crate::settings::MAX_INSTANCES * 2;

fn record_admin_report(
    records: &mut HashMap<String, AdminSlot>,
    report: AdminReport,
    saved_target: Option<String>,
    kind: AdminReportKind,
    protected: &HashSet<String>,
) {
    let instance = report.request.instance_id.clone();
    let id = report.request.id;
    let changes = report.outcome.may_have_changed(report.request.op);
    let record = AdminRecord {
        report,
        saved_target,
    };
    let slot = records.entry(instance.clone()).or_default();
    match kind {
        AdminReportKind::Provisional => {
            if slot.changed.as_ref().is_none_or(|old| id > old.id())
                && slot.attempt.as_ref().is_none_or(|old| id > old.id())
                && slot.provisional.as_ref().is_none_or(|old| id > old.id())
            {
                slot.provisional = Some(record);
            }
        }
        AdminReportKind::Final => {
            // Only the same request's late answer (accepted once by the tracker) clears its
            // provisional placeholder; prior `changed` stays intact if the late answer changed
            // nothing (`NotStarted` or `Rejected`).
            if slot.provisional.as_ref().is_some_and(|old| old.id() == id) {
                slot.provisional = None;
            }
            if changes {
                if slot.provisional.is_none()
                    && slot.changed.as_ref().is_none_or(|old| id > old.id())
                    && slot.attempt.as_ref().is_none_or(|old| old.id() != id)
                {
                    if slot.attempt.as_ref().is_some_and(|old| old.id() < id) {
                        slot.attempt = None;
                    }
                    slot.changed = Some(record);
                }
            } else if slot.provisional.as_ref().is_none_or(|old| id > old.id())
                && slot.changed.as_ref().is_none_or(|old| id > old.id())
                && slot.attempt.as_ref().is_none_or(|old| id > old.id())
            {
                slot.attempt = Some(record);
            }
        }
    }
    while records.len() > ADMIN_REPORT_LIMIT {
        // Of the instances that may go: first those whose results are all settled, then those with
        // a result not known to be done; the oldest first within each.
        let victim = records
            .iter()
            .filter(|(id, _)| **id != instance && !protected.contains(*id))
            .min_by_key(|(_, slot)| (slot.unresolved(), slot.newest()))
            .map(|(id, _)| id.clone());
        let Some(victim) = victim else { break };
        records.remove(&victim);
    }
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// The gate of the window of this thread, reachable without borrowing `UI`: closed when the
    /// window is destroyed by whatever path (`WM_DESTROY`), a net under `Ui::finish`.
    static GATE: RefCell<Option<Arc<Gate>>> = const { RefCell::new(None) };
    static CLOSE_ADMISSIONS: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

fn wide(text: &str) -> Vec<u16> {
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain([0])
        .collect()
}

/// Hands an operation to the operations thread (`ops.send`), recorded by the UI event diagnostics
/// when they are on (`diag::op_enqueue`; nothing else changes). True when it was handed over.
fn send_op(ops: &Sender<Op>, op: Op) -> bool {
    if !crate::diag::enabled() {
        return ops.send(op).is_ok();
    }
    let op_seq = crate::diag::op_enqueue(op.diag_kind(), op.diag_corr());
    let sent = ops.send(op).is_ok();
    if !sent {
        crate::diag_event!("op_enqueue_failed", "op_seq" => crate::diag::V::U(op_seq));
    }
    sent
}

/// An administration result's class as a fixed word for the UI event diagnostics: what kind of
/// answer it was, never its codes, generation or effects' text.
pub fn outcome_word(outcome: &AdminOutcome) -> &'static str {
    match outcome {
        AdminOutcome::NotStarted(NotStarted::TimedOut) => "not_started_timed_out",
        AdminOutcome::NotStarted(NotStarted::Cancelled) => "not_started_cancelled",
        AdminOutcome::NotStarted(_) => "not_started",
        AdminOutcome::Answered(AdminResult::Status(_)) => "answered_status",
        AdminOutcome::Answered(AdminResult::Approved { .. }) => "answered_approved",
        AdminOutcome::Answered(AdminResult::Withdrawn { .. }) => "answered_withdrawn",
        AdminOutcome::Answered(AdminResult::Forgotten { .. }) => "answered_forgotten",
        AdminOutcome::Answered(AdminResult::Rejected { .. }) => "answered_rejected",
        AdminOutcome::Answered(AdminResult::Failed { .. }) => "answered_failed",
        AdminOutcome::Answered(AdminResult::Partial { .. }) => "answered_partial",
        AdminOutcome::Unknown(Unknown::TimedOut) => "unknown_timed_out",
        AdminOutcome::Unknown(Unknown::Cancelled) => "unknown_cancelled",
        AdminOutcome::Unknown(_) => "unknown",
    }
}

/// Appends one line to the verification log. The line and its end are one write, so the lines of
/// several threads (the UI and every supervisor's observer) never run into each other.
pub fn append_log(path: &Option<PathBuf>, text: &str) {
    if let Some(path) = path {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = file.write_all(format!("{text}\n").as_bytes());
        }
    }
}

impl Ui {
    fn log(&self, text: &str) {
        append_log(&self.log, text);
    }

    fn record_admin_report(&mut self, report: AdminReport, saved_target: Option<String>) {
        let protected = self.admin_protected_ids();
        record_admin_report(
            &mut self.admin_last,
            report,
            saved_target,
            AdminReportKind::Final,
            &protected,
        );
    }

    fn record_provisional_admin_report(
        &mut self,
        report: AdminReport,
        saved_target: Option<String>,
    ) {
        let protected = self.admin_protected_ids();
        record_admin_report(
            &mut self.admin_last,
            report,
            saved_target,
            AdminReportKind::Provisional,
            &protected,
        );
    }

    /// The instances whose administration results are never dropped to keep the map bounded
    /// (R2-02): those of the settings in force (the last valid reading, kept while the file cannot
    /// be used), those the manager still lists (one that left the settings and still runs, or
    /// stops), and the one selected, in flight or pending.
    fn admin_protected_ids(&self) -> HashSet<String> {
        let mut ids: HashSet<String> = self
            .controller
            .as_ref()
            .and_then(|state| state.settings.as_ref())
            .map(|settings| {
                settings
                    .instances
                    .iter()
                    .map(|instance| instance.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        ids.extend(self.manager.statuses().into_iter().map(|status| status.id));
        ids.extend(
            [&self.admin_selection, &self.admin_flight]
                .into_iter()
                .flatten()
                .map(|selection| selection.instance_id.clone()),
        );
        if let Some(request) = self.admin_tracker.pending() {
            ids.insert(request.instance_id.clone());
        }
        ids
    }

    fn admin_change_in_progress(&self) -> bool {
        self.regeneration_flight.is_some()
            || !self.admin_tracker.has_controller_ended()
                && self
                    .admin_tracker
                    .pending()
                    .is_some_and(|request| request.op.changes_state())
    }

    fn sync_dialog_admin_selection(&mut self, generation: u64) {
        if self.quitting
            || self.quit_asked()
            || self.dialog.phase() != (DialogPhase::Open { generation })
        {
            return;
        }
        let selection = dialog::admin_selection(generation);
        if selection != self.admin_selection {
            self.on_admin_selection(generation);
        }
    }

    /// Handles what is in the channel. The dialog is reconciled with its window first, before every
    /// operation (an operation is never refused for a dialog whose window is already gone, and
    /// never accepted while one exists), and last.
    fn drain(&mut self) {
        self.reconcile_dialog(false);
        while let Ok(msg) = self.rx.try_recv() {
            if msg.is_operation() {
                self.reconcile_dialog(false);
            }
            self.handle(msg);
        }
        self.reconcile_dialog(false);
        // A watch timer that could not be set is tried again whenever the UI runs (R2-F4).
        self.update_watch();
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Instance {
                id,
                incarnation,
                snapshot,
            } => {
                if !self.manager.on_snapshot(&id, incarnation, snapshot) {
                    self.log(&format!(
                        "report ignored instance={id} incarnation={incarnation}"
                    ));
                }
                self.refresh();
                self.check_regeneration_restart();
            }
            Msg::Controller(state, done) => {
                self.ops_done = self.ops_done.max(done);
                self.on_controller(state);
                self.settle_connect();
                self.settle_regeneration();
                // An operation that held back the settings dialog may have finished.
                self.try_open_dialog();
            }
            Msg::ControllerEnded => {
                // It will finish nothing more: whatever the dialog waited for is over, and what the
                // dialog shows says so (review round 1, S2C3-04: drawn once, when it changed).
                if self.controller_end_seen() {
                    self.refresh();
                }
                self.try_open_dialog();
            }
            Msg::Menu(id) => match click(&id, self.build) {
                Click::Tray(action) => self.act(action),
                Click::Instance(id, op) => self.instance_act(&id, op),
                Click::Stale => self.log("menu ignored stale_build"),
                Click::Unknown => self.log("menu ignored id_unknown"),
            },
            Msg::Act(action) => self.act(action),
            Msg::InstanceAct(id, op) => self.instance_act(&id, op),
            Msg::Quit => self.begin_quit(),
            Msg::QuitDone(report) => {
                // Taken: from now on the quit thread's bound does nothing (R2-F2).
                self.quit_receipt.take();
                self.log(&format!("quit_done_via={}", self.draining));
                self.finish(report)
            }
            Msg::Probe => self.probe(),
            Msg::InjectIconLoss => self.inject_icon_loss(),
            Msg::SimulateTaskbarCreated => self.simulate_taskbar_created(),
            Msg::ProbeRect => {
                let present = self.tray.as_ref().is_some_and(|tray| tray.rect().is_some());
                self.log(&format!("probe icon_rect_now={present}"));
            }
            Msg::OpenMenuProbe => {
                // Opened from the window procedure, outside this borrow, so that the messages the
                // modal loop dispatches (ours included) are handled while it is open.
                // SAFETY: a message to our own window.
                unsafe { PostMessageW(self.hwnd, WM_PROBE_MENU, 0, 0) };
            }
            Msg::CloseMenuProbe => {
                self.log(&format!("probe menu_close menu_open={}", menu_open()));
                // SAFETY: closes the menu shown by this thread, if any.
                unsafe { EndMenu() };
            }
            Msg::SendWhileBusy(message, wparam, lparam) => {
                self.log(&format!(
                    "probe send_while_busy message={message:#x} wparam={wparam}"
                ));
                // SAFETY: a message sent to our own window, from inside this handler: it finds the
                // UI borrowed, as one sent by Windows meanwhile would.
                unsafe { SendMessageW(self.hwnd, message, wparam, lparam) };
                if message == WM_ENDSESSION && lparam == 1 {
                    std::thread::sleep(Duration::from_millis(650));
                    // SAFETY: repeat the synthetic notification while the same UI borrow is held.
                    unsafe { SendMessageW(self.hwnd, message, wparam, 0) };
                }
                // An operation handled after it, in the same handler: refused once a quit was asked.
                self.act(Action::StartAll);
            }
            Msg::EndOperationsProbe(panic) => {
                self.log(&format!("probe end_operations panic={panic}"));
                if panic {
                    // A reload, handed on past the dialog's refusal (a probe, not a user's), whose
                    // publication panics: the thread ends abnormally.
                    fault::arm(Fault::OperationPanic, 1);
                    if let Some(ops) = &self.ops {
                        if send_op(ops, Op::Act(Action::Reload)) {
                            self.ops_sent += 1;
                        }
                    }
                } else {
                    // The queue closed: the thread finishes and ends in order.
                    self.ops = None;
                }
            }
            Msg::SelfTestAdminReport(report) => {
                if fault::enabled() {
                    self.settle_admin(&report);
                    self.refresh();
                }
            }
        }
    }

    /// A quit was asked for (by a close or the session's end that came while the UI was borrowed)
    /// or has begun: from then on no operation and no start (R2-F3).
    fn quit_asked(&self) -> bool {
        self.quitting || QUIT_ASKED.with(Cell::get)
    }

    /// A menu's modal loop ended (two hops ago): the deferred rebuild for the latest state, and a
    /// quit that waited for it.
    ///
    /// In this order (NEW-4): first whatever the loop's click sent is handled, while the menu it
    /// names is still the one shown (the stage is still `Closing`, so nothing is rebuilt meanwhile);
    /// then the loop counts as ended; then a quit that waited for it finishes, or the rebuild that
    /// waited is done. A loop that began again meanwhile keeps everything waiting.
    ///
    /// `exit`: which ended loop this is for (R2-F1): the notice of an earlier loop settles nothing
    /// (the latest loop's own notice, or the watch, does).
    fn on_menu_closed(&mut self, exit: u64) {
        self.log(&format!("menu_closed exit={exit}"));
        self.drain();
        if self.tray.is_none() {
            return; // finished meanwhile
        }
        let exited = MENU_LOOPS_EXITED.load(Ordering::SeqCst);
        if !MenuCloseWatch::notice_is_current(exit, exited) {
            self.log(&format!(
                "menu_closed ignored=earlier_loop exit={exit} latest={exited}"
            ));
            return;
        }
        let stage = menu_stage().settled();
        set_menu_stage(stage);
        if !stage.may_rebuild() {
            return;
        }
        self.stop_timer(MENU_WATCH_TIMER);
        if let QuitStep::Finish(report) = self.quit_gate.menu_closed() {
            self.stop_timer(MENU_CLOSE_TIMER);
            self.finish_now(report);
            return;
        }
        if self.rebuild_deferred {
            self.refresh();
        }
        // A settings dialog asked for from the menu is made only now: no menu loop runs, and the
        // click that asked for it (and any other the loop posted) has been handled.
        self.try_open_dialog();
    }

    /// The watch over a menu loop's end (R2-F1; its own timer, or the dialog's watch timer): the
    /// latest loop's end, seen `Closing` on enough ticks in a row with no loop begun since, is
    /// handled as if its notice had come. Never a loop that runs (`Open`).
    fn check_menu_close(&mut self) {
        let stage = menu_stage();
        let entered = MENU_LOOPS_ENTERED.load(Ordering::SeqCst);
        let exited = MENU_LOOPS_EXITED.load(Ordering::SeqCst);
        let due = self.menu_watch.tick(stage, entered, exited);
        if stage != MenuStage::Closing {
            self.stop_timer(MENU_WATCH_TIMER); // nothing to watch (a new end sets it again)
            return;
        }
        if due {
            MENU_RECOVERIES.fetch_add(1, Ordering::SeqCst);
            self.log(&format!("menu_closed_recovered exit={exited}"));
            self.on_menu_closed(exited);
        }
    }

    /// Whether nothing can confirm the latest menu loop's end: its notice could not be posted, the
    /// watch over it could not be set, and the dialog's watch timer is not set either (R2-F1).
    fn menu_end_unconfirmable(&self) -> bool {
        menu_stage() == MenuStage::Closing
            && MENU_HOP_FAILED.load(Ordering::SeqCst)
            && MENU_WATCH_FAILED.load(Ordering::SeqCst)
            && !self.watch_armed
    }

    /// The latest loop's end can be confirmed by nothing: a settings dialog request that waits for
    /// it is dropped (operations accepted again). The menu is left as it is: it settles with the
    /// next loop's end; its handles are never dropped without one.
    fn menu_close_unconfirmed(&mut self) {
        self.log("menu_close_unconfirmed hop_failed=true watch_failed=true");
        if self.menu_end_unconfirmable() && self.dialog.drop_waiting() {
            self.log("dialog_request_dropped reason=menu_close_unconfirmed");
            self.refresh();
        }
    }

    /// A message kept while the UI was borrowed could not be posted (R2-F3): what makes up for it.
    fn on_deferred_lost(&mut self, message: u32) {
        self.log(&format!("deferred_post_failed message={message:#x}"));
        match message {
            // The end of a menu loop: its watch (set again here) settles it.
            WM_MENU_CLOSED => {
                MENU_HOP_FAILED.store(true, Ordering::SeqCst);
                if !arm_menu_watch(self.hwnd) {
                    self.menu_close_unconfirmed();
                }
            }
            // The dialog's own messages: what they would have done is found by the reconciliation
            // (a creation not run, a window gone or made), now and on the watch timer.
            _ => {
                self.reconcile_dialog(false);
                self.update_watch();
            }
        }
    }

    /// The wait for an open menu ran out (NEW-1).
    fn on_menu_close_deadline(&mut self) {
        self.stop_timer(MENU_CLOSE_TIMER);
        if let QuitStep::Abandon(report) = self.quit_gate.deadline() {
            self.abandon(Some(report), "menu_close_timeout");
        }
    }

    /// Ends an incomplete quit. Process exit releases the windows and jobs.
    fn abandon(&mut self, report: Option<QuitReport>, why: &str) -> ! {
        if let Some(report) = report {
            self.log(&format!("quit_done {}", report.describe()));
        }
        self.log(&format!(
            "quit_incomplete reason={why} since_quit_ms={}",
            self.quit_began
                .map_or(0, |began| began.elapsed().as_millis())
        ));
        self.log(&format!(
            "destroyed_during_picker={}",
            dialog::destroyed_during_picker()
        ));
        self.log("exit=incomplete");
        self.wake.gate().close();
        std::process::exit(EXIT_QUIT_INCOMPLETE);
    }

    /// The popup menu the icon shows now (for the self-test's probe).
    fn popup_handle(&self) -> isize {
        self.menu.hpopupmenu()
    }

    /// The operations thread read the file (at start, after a reload, after creating it) or did an
    /// operation. A new reading is handed to the manager once: a valid file's instances are taken,
    /// a file that cannot be used changes none. The first state also starts the instances that ask
    /// for it (once per tray start).
    fn on_controller(&mut self, state: ControllerState) {
        let step = controller_step(
            state.revision,
            self.seen_revision,
            self.controller.as_ref() == Some(&state),
            self.started_automatically,
            self.copy_failed,
        );
        if step.forget_copy_failure {
            self.copy_failed = false;
        }
        if !step.take {
            if step.refresh {
                self.refresh(); // only the forgotten copy failure changed (NEW-5)
            } else if state.revision < self.seen_revision {
                // An older reading than one already taken: never rolls the state back.
                self.log(&format!(
                    "controller ignored stale_revision={} seen={}",
                    state.revision, self.seen_revision
                ));
            }
            return;
        }
        // Handed to the manager in one way (`InstanceManager::take_reading`): a new reading, and
        // the result of a save this UI had taken as not known (review round 2, R2-F1: such a result
        // never lifts the restriction by itself).
        let new_reading = step.apply && !self.quitting;
        if new_reading {
            self.seen_revision = state.revision;
            if let Some(code) = &state.settings_invalid {
                self.log(&format!("settings_error={code}"));
            }
        }
        let late = state
            .save
            .as_ref()
            .filter(|report| !self.quitting && self.late_unknown(report.id).is_some())
            .map(|report| report.outcome.clone());
        let reading =
            new_reading.then_some((state.settings_invalid.as_deref(), state.settings.as_ref()));
        for change in self.manager.take_reading(reading, late.as_ref()) {
            self.log(&format!("settings_change={change:?}"));
        }
        if let Some(outcome) = &late {
            self.log(&format!(
                "save_late_result outcome={outcome:?} restriction={}",
                match self.manager.settings_error() {
                    Some(code) => code,
                    None => "none".into(),
                }
            ));
        }
        // Taken by the manager (or not, while quitting) before the dialog hears of the result.
        let applied = step.apply && !self.quitting;
        let report = state.save.clone();
        let admin_report = state.admin.clone();
        let delete_report = state.deletion.clone();
        if self
            .orphan_recovery_flight
            .as_ref()
            .is_some_and(|(origin, id)| {
                state
                    .orphan_recovery
                    .as_ref()
                    .is_some_and(|report| report.origin == *origin && report.instance_id == *id)
            })
        {
            self.orphan_recovery_flight = None;
        }
        *self.probes.controller.lock().expect("controller") = Some(state.clone());
        self.controller = Some(state);
        if let Some(report) = report {
            self.settle_save(&report, applied);
        }
        if let Some(report) = delete_report {
            self.settle_delete(report);
        }
        if let Some(report) = admin_report.as_ref() {
            self.settle_admin(report);
        }
        if !self.started_automatically && !self.quit_asked() {
            self.started_automatically = true;
            let started = self.manager.autostart();
            self.log(&format!("autostart instances={}", started.len()));
        }
        self.refresh();
    }

    /// A click on one of the tray's own items. Nothing is drawn for it here: the result arrives as a
    /// state report. After the check item the mark is put back to what the settings say (the control
    /// flips itself on click).
    fn act(&mut self, action: Action) {
        if self.quit_asked() || !self.quit_gate.accepts_operations() {
            if !self.quitting {
                self.log(&format!("refused=quit_asked action={action:?}"));
            }
            return; // no operation is accepted while quitting (or once a quit was asked)
        }
        if action == Action::OpenSettingsDialog {
            return self.request_dialog();
        }
        // Decided now, when it is carried out, never by what the menu showed when it was clicked.
        if self.refused_for_dialog(&format!("action={action:?}")) {
            return;
        }
        self.log(&format!("action={action:?}"));
        self.copy_failed = false;
        match action {
            Action::StartAll => {
                let started = self.manager.start_all();
                self.log(&format!("start_all instances={}", started.len()));
            }
            Action::StopAll => {
                let stopped = self.manager.stop_all();
                self.log(&format!("stop_all instances={}", stopped.len()));
            }
            Action::Quit => self.begin_quit(),
            Action::OpenSettingsDialog => {}
            other => {
                if let Some(ops) = &self.ops {
                    if send_op(ops, Op::Act(other)) {
                        self.ops_sent += 1;
                    }
                }
            }
        }
        self.refresh();
    }

    /// A user operation arrived while the settings dialog is asked for, shown or closing: refused
    /// (and logged), whatever menu or script it came from.
    fn refused_for_dialog(&mut self, what: &str) -> bool {
        if !self.dialog.blocks_operations() {
            return false;
        }
        self.log(&format!(
            "refused=dialog_{} {what}",
            match self.dialog.phase() {
                DialogPhase::Closed => "closed",
                DialogPhase::Requested { .. } => "requested",
                DialogPhase::Open { .. } => "open",
                DialogPhase::Closing { .. } => "closing",
            }
        ));
        self.probes.refused.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// The menu's "MCP server settings…" (Slice 2C-2).
    fn request_dialog(&mut self) {
        match self.dialog.request() {
            DialogRequest::Accepted => {
                self.log("dialog_requested");
                self.refresh(); // every operation is shown disabled from now on
                self.try_open_dialog();
            }
            DialogRequest::Front(generation) => {
                self.log(&format!("dialog_front generation={generation}"));
                self.post(WM_DIALOG_FRONT, generation as WPARAM);
            }
            DialogRequest::Pending => self.log("dialog_request ignored=pending"),
            DialogRequest::Quitting => self.log("dialog_request ignored=quitting"),
        }
    }

    /// Whether every operation handed to the operations thread has finished (or the thread has
    /// ended and will finish none). Peeks at how the thread ended without losing it for the quit.
    fn operations_idle(&mut self) -> bool {
        if self.ops_sent <= self.ops_done {
            return true;
        }
        self.take_controller_end();
        self.controller_ended.is_some()
    }

    /// Reads how the operations thread ended, if it did (before the quit, so early: a panic, or it
    /// never ran), without losing it: it is kept and handed on to the quit as it is. Nothing once
    /// the quit has the receiver.
    fn take_controller_end(&mut self) {
        if self.controller_ended.is_some() {
            return;
        }
        let Some(done) = &self.controller_done else {
            return;
        };
        let ended = match done.try_recv() {
            Ok(exit) => Ok(exit),
            Err(TryRecvError::Disconnected) => Err(()),
            Err(TryRecvError::Empty) => return,
        };
        self.controller_ended = Some(ended);
        if self.regeneration_flight.take().is_some() {
            dialog::connect_notice(Key::RegenerateUnknown);
        }
        if self.token_flight.take().is_some() {
            dialog::connect_notice(Key::DialogControllerEnded);
        }
        dialog::clear_connect();
        // Its one report is read (review round 2, R2-03): the receiver says no more than that it
        // was disconnected, so it is let go. The quit is handed `controller_ended` as it is; were
        // the receiver kept, a reading after the quit took that would log an end "lost".
        self.controller_done = None;
        if let Some(request) = self.delete_flight.clone() {
            if !self.quitting {
                self.manager.load_failed(crate::controller::SAVE_UNKNOWN);
            }
            self.delete_last = Some(DeleteReport {
                request,
                outcome: DeleteOutcome::Unknown,
            });
        }
        if let Some(ended) = self.admin_tracker.controller_ended() {
            let saved_target = self
                .admin_flight
                .as_ref()
                .map(|flight| flight.saved_target.clone());
            match ended {
                AdminControllerEnd::NotSent(request) => {
                    if request.op == AdminOp::Status {
                        self.admin_state = ApprovalView::Failed("controller_ended".into());
                    } else {
                        self.record_admin_report(
                            AdminReport {
                                request,
                                outcome: AdminOutcome::NotStarted(NotStarted::ControllerEnded),
                            },
                            saved_target,
                        );
                    }
                    self.admin_flight = None;
                }
                AdminControllerEnd::Unknown(request) => {
                    self.admin_state = ApprovalView::Unknown;
                    if request.op != AdminOp::Status {
                        self.record_provisional_admin_report(
                            AdminReport {
                                request,
                                outcome: AdminOutcome::Unknown(Unknown::ControllerEnded),
                            },
                            saved_target,
                        );
                    }
                }
            }
            self.admin_recheck = false;
        }
        // A save it had and never reported (Slice 2C-4): whether it was written is not known (the
        // thread may have ended after the write and before its report). Never said to be "not
        // saved", never taken as saved.
        if let Some(flight) = self.saving.take() {
            self.log(&format!(
                "save_done id={} generation={} outcome=Unknown reason=controller_ended",
                flight.id, flight.generation
            ));
            // Review round 1 (S2C4-04, path A): the file may hold the new settings (a new target
            // too) while the manager has the old ones: nothing starts on them any more (as for a
            // file that cannot be used). What runs keeps running; it is said so.
            if !self.quitting {
                self.manager.load_failed(crate::controller::SAVE_UNKNOWN);
                self.log(&format!(
                    "settings_error={} reason=save_result_lost",
                    crate::controller::SAVE_UNKNOWN
                ));
            }
            self.saved = Some(SaveDone {
                generation: flight.generation,
                view: SaveView::Done {
                    id: flight.id,
                    outcome: crate::settings::SaveOutcome::Unknown,
                    applied: false,
                },
            });
        }
        self.log(&format!(
            "operations_thread_ended early=true exit={} sent={} done={}",
            match ended {
                Ok(ControllerExit::Completed) => "completed",
                Ok(ControllerExit::Panicked) => "panicked",
                Err(()) => "lost",
            },
            self.ops_sent,
            self.ops_done
        ));
    }

    /// Posts the creation of a requested dialog once nothing stands in the way: no menu loop, no
    /// operation in flight, no quit (`DialogFlow::begin_create`). Called whenever one of these may
    /// have changed: the request, the end of a menu loop, a controller report.
    fn try_open_dialog(&mut self) {
        if self.dialog.phase() != (DialogPhase::Requested { scheduled: None }) {
            return;
        }
        let menu_closed = menu_stage().may_rebuild();
        let idle = self.operations_idle();
        match self.dialog.begin_create(menu_closed, idle) {
            Some(generation) => {
                self.probes.dialog_wait.store(WAIT_NONE, Ordering::SeqCst);
                self.last_wait = None;
                self.log(&format!("dialog_create_posted generation={generation}"));
                let posted = if fault::take(Fault::CreatePostLost) {
                    true // self-test: "posted", and never arrives
                } else if fault::take(Fault::CreatePostFail) {
                    false
                } else {
                    self.post(WM_DIALOG_CREATE, generation as WPARAM)
                };
                if !posted {
                    // Not given up at once, not retried at once: the watch timer schedules it again.
                    let fix = self.dialog.create_lost(generation);
                    self.log(&format!(
                        "dialog_create_lost generation={generation} reason=post fix={fix:?}"
                    ));
                    self.refresh();
                }
            }
            None => {
                self.probes.dialog_wait.store(
                    if !idle {
                        WAIT_OPERATIONS
                    } else if !menu_closed {
                        WAIT_MENU
                    } else {
                        WAIT_NONE
                    },
                    Ordering::SeqCst,
                );
                if !menu_closed && self.menu_end_unconfirmable() {
                    self.menu_close_unconfirmed();
                    self.store_dialog_probe();
                    return;
                }
                if self.last_wait != Some((menu_closed, idle)) {
                    self.last_wait = Some((menu_closed, idle));
                    self.log(&format!(
                        "dialog_waits menu_closed={menu_closed} operations_idle={idle}"
                    ));
                }
            }
        }
        self.store_dialog_probe();
    }

    /// The posted creation of `generation` is about to run (outside the UI's borrow): the language
    /// to make it in, or `None` when it is not due any more (the quit came, or a menu was opened in
    /// between: then it waits for that menu to close).
    fn dialog_create_due(&mut self, generation: u64) -> Option<Lang> {
        let due = self
            .dialog
            .create_due(generation, menu_stage().may_rebuild());
        if !due {
            self.log(&format!(
                "dialog_create_skipped generation={generation} phase={:?}",
                self.dialog.phase()
            ));
        } else {
            // Made with what is known now (whatever changed while it was asked for), read in its
            // WM_INITDIALOG (Slice 2C-3).
            // An end of the operations thread not yet seen is seen now (read, not lost).
            self.take_controller_end();
            let snapshot = self.dialog_snapshot(self.manager.statuses(), generation);
            dialog::offer(generation, snapshot);
        }
        self.store_dialog_probe();
        due.then_some(self.lang)
    }

    /// What the dialog's window reported (`dialog::EVENT_*`), for the dialog of `generation`. An
    /// event of another generation than the current one changes nothing.
    fn on_dialog_event(&mut self, generation: u64, event: isize) {
        match event {
            EVENT_CREATED => match self.dialog.created(generation) {
                DialogCreated::Open => {
                    self.log(&format!("dialog_opened generation={generation}"));
                    self.on_admin_selection(generation);
                }
                DialogCreated::Known => self.log(&format!(
                    "dialog_created_report late generation={generation}"
                )),
                DialogCreated::Destroy => {
                    self.log(&format!(
                        "dialog_destroy reason=not_expected generation={generation}"
                    ));
                    self.destroy_dialog(generation);
                }
            },
            EVENT_CREATE_FAILED => {
                if self.dialog.create_failed(generation) {
                    self.log(&format!("dialog_create_failed generation={generation}"));
                }
            }
            EVENT_SAVE => self.take_dialog_save(generation),
            dialog::EVENT_ORPHAN_RECOVERY => self.recover_orphan_intent(generation),
            EVENT_ADMIN => self.take_dialog_admin(generation),
            dialog::EVENT_CONNECT => self.take_connect(generation),
            EVENT_SELECTION => self.on_admin_selection(generation),
            EVENT_CLOSE
                if self
                    .saving
                    .is_some_and(|flight| flight.generation == generation)
                    || self.admin_change_in_progress()
                        && self.admin_tracker.pending().is_some_and(|request| {
                            request.origin == generation && request.op.changes_state()
                        }) =>
            {
                // A save of it runs (Slice 2C-4): never closed by the person meanwhile (the
                // dialog refuses it itself as well); the quit and the session's end still close it.
                self.log(&format!(
                    "dialog_close refused=saving generation={generation}"
                ));
            }
            EVENT_CLOSE => {
                if self.dialog.close_asked(generation) {
                    // OK, Cancel, Esc and the close button alike: closed, nothing saved.
                    self.log(&format!("dialog_close generation={generation}"));
                    self.destroy_dialog(generation);
                } else {
                    self.log(&format!("dialog_close ignored generation={generation}"));
                }
            }
            EVENT_DESTROYED => {
                if self.dialog.destroyed(generation) {
                    self.log(&format!("dialog_destroyed generation={generation}"));
                    self.admin_selection = None;
                    self.admin_state = if self.admin_tracker.has_controller_ended() {
                        ApprovalView::Unknown
                    } else {
                        ApprovalView::Unchecked
                    };
                    self.admin_recheck = false;
                } else {
                    self.log(&format!("dialog_destroyed ignored generation={generation}"));
                }
            }
            _ => {}
        }
        self.refresh();
    }

    /// The settings dialog of `generation` asks for a save (Slice 2C-4; its notice, or the watch
    /// timer that found it waiting). Handed to the operations thread, as an operation like any
    /// other, only for the dialog shown now, with no other save running, while the operations
    /// thread runs and no quit was asked; otherwise nothing is written and the dialog is told so.
    fn take_dialog_save(&mut self, generation: u64) {
        let Some(ask) = dialog::take_save(generation) else {
            return; // taken already (its notice and the watch timer both looked), or another's
        };
        let refusal = if self.dialog.phase() != (DialogPhase::Open { generation }) {
            Some("dialog_not_open")
        } else if self.saving.is_some() {
            Some("save_running")
        } else if self.admin_change_in_progress() {
            Some("admin_running")
        } else if self.quit_asked() {
            Some("quitting")
        } else if self.controller_ended.is_some() || self.ops.is_none() {
            Some("controller_ended")
        } else {
            None
        };
        let sent = refusal.is_none()
            && self.ops.as_ref().is_some_and(|ops| {
                send_op(
                    ops,
                    Op::Save(SaveRequest {
                        id: ask.id,
                        basis: ask.basis,
                        next: ask.next,
                    }),
                )
            });
        if sent {
            dialog::clear_connect();
            self.ops_sent += 1;
            self.saving = Some(InFlight {
                generation,
                id: ask.id,
                close_after: ask.close_after,
            });
            self.log(&format!(
                "save_sent id={} generation={generation} close_after={}",
                ask.id, ask.close_after
            ));
        } else {
            self.saved = Some(SaveDone {
                generation,
                view: SaveView::NotSent(ask.id),
            });
            self.log(&format!(
                "save_not_sent id={} generation={generation} reason={}",
                ask.id,
                refusal.unwrap_or("queue_closed")
            ));
        }
        self.refresh();
    }

    fn admin_target_valid(&self, selection: &AdminSelection) -> bool {
        if self.quit_asked()
            || self.controller_ended.is_some()
            || self.saving.is_some()
            || self.manager.settings_error().is_some()
        {
            return false;
        }
        let Some(state) = &self.controller else {
            return false;
        };
        state.settings_invalid.is_none()
            && state.revision == selection.revision
            && state
                .settings
                .as_ref()
                .and_then(|settings| settings.instance(&selection.instance_id))
                .is_some_and(|saved| saved.vault_path == selection.saved_target)
    }

    fn take_connect(&mut self, generation: u64) {
        use dialog::ConnectAction;
        let Some((context, action)) = dialog::take_connect(generation) else {
            return;
        };
        let selection = &context.selection;
        self.take_controller_end();
        if self.quit_asked()
            || self.dialog.phase() != (DialogPhase::Open { generation })
            || dialog::connect_context(generation).as_ref() != Some(&context)
        {
            dialog::clear_connect();
            return;
        }
        if action == ConnectAction::Endpoint {
            let endpoint = self
                .dialog_snapshot(self.manager.statuses(), generation)
                .instances
                .into_iter()
                .find(|s| s.status.id == selection.instance_id)
                .and_then(|s| crate::dialog_model::connect_endpoint(&s));
            if let Some(endpoint) = endpoint {
                self.copy_connect(&endpoint);
            } else {
                dialog::connect_notice(Key::ValueUnknown);
            }
            return;
        }
        let gate = self.manager.deletion_gate();
        let denied = if self.controller_ended.is_some() {
            Some(Key::DialogControllerEnded)
        } else if self.manager.deletions_unavailable() {
            Some(Key::TokenUnavailable)
        } else if !gate.token_allowed(&selection.instance_id) {
            Some(Key::TokenPendingDeletion)
        } else if self.regeneration_flight.is_some()
            || self.regeneration_restart.is_some()
            || (action != ConnectAction::Regenerate && self.token_flight.is_some())
            || !self.admin_target_valid(selection)
            || (self.ops_sent != self.ops_done
                && !(action == ConnectAction::Regenerate
                    && self.token_flight.is_some()
                    && self.ops_sent.checked_sub(self.ops_done) == Some(1)))
            || self.admin_tracker.pending().is_some()
            || self.delete_flight.is_some()
        {
            Some(Key::TokenUnavailable)
        } else if context.approval.is_none() {
            Some(match &self.admin_state {
                ApprovalView::Known(report) if report.approval == crate::admin::Relation::None => {
                    Key::TokenNotApproved
                }
                ApprovalView::Known(report)
                    if report.approval == crate::admin::Relation::OtherTarget =>
                {
                    Key::TokenOtherTarget
                }
                _ => Key::TokenUnverified,
            })
        } else {
            None
        };
        if let Some(key) = denied {
            if action == ConnectAction::Show {
                dialog::clear_connect();
            }
            dialog::connect_notice(key);
            return;
        }
        let Some(id) = self.ops_sent.checked_add(1) else {
            dialog::clear_connect();
            dialog::connect_notice(Key::TokenUnavailable);
            return;
        };
        let request = AdminRequest {
            id,
            origin: generation,
            op: AdminOp::Status,
            instance_id: selection.instance_id.clone(),
            vault_path: Some(selection.saved_target.clone()),
        };
        let (tx, result) = mpsc::channel();
        if action == ConnectAction::Regenerate {
            self.send_regeneration(context, request);
            return;
        }
        let op = Op::ReadToken(request, selection.revision, gate, tx);
        if self.ops.as_ref().is_some_and(|ops| send_op(ops, op)) {
            self.ops_sent = id;
            self.token_flight = Some(TokenFlight {
                context,
                action,
                result,
            });
        } else {
            dialog::clear_connect();
            dialog::connect_notice(Key::DialogControllerEnded);
        }
    }

    fn send_regeneration(&mut self, context: dialog::ConnectContext, request: AdminRequest) {
        let selection = context.selection;
        if !dialog::regeneration_allowed(selection.generation) {
            dialog::connect_notice(Key::RegenerateRejected);
            return;
        }
        let Some(generation) = context.approval else {
            return;
        };
        let Some(target) = self
            .manager
            .begin_regeneration(&selection.instance_id, &selection.saved_target)
        else {
            dialog::connect_notice(Key::RegenerateRejected);
            return;
        };
        dialog::invalidate_for_regeneration();
        self.token_flight = None;
        let id = request.id;
        let job = crate::connect::RegenerationRequest {
            request,
            revision: selection.revision,
            generation,
            cancel: self.admin_cancel.clone(),
            target,
        };
        let (tx, result) = mpsc::channel();
        if self
            .ops
            .as_ref()
            .is_some_and(|ops| send_op(ops, Op::Regenerate(job, tx)))
        {
            self.ops_sent = id;
            self.regeneration_flight = Some(RegenerationFlight { selection, result });
            dialog::connect_notice(Key::RegenerateWorking);
            self.refresh();
        } else {
            dialog::connect_notice(Key::DialogControllerEnded);
        }
    }

    fn settle_regeneration(&mut self) {
        use crate::connect::RegenerationOutcome as Outcome;
        if self.regeneration_flight.is_none() {
            return;
        }
        self.take_controller_end();
        let Some(flight) = &self.regeneration_flight else {
            return;
        };
        let completion = match flight.result.try_recv() {
            Ok(completion) => Some(completion),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return,
        };
        let RegenerationFlight { selection, .. } =
            self.regeneration_flight.take().expect("in flight");
        let open = self.dialog.phase()
            == (DialogPhase::Open {
                generation: selection.generation,
            })
            && dialog::admin_selection(selection.generation).as_ref() == Some(&selection);
        let mut key = Key::RegenerateUnknown;
        if let Some(completion) = completion {
            let restart = completion.restart
                && completion.target.restart_permitted()
                && open
                && self.admin_target_valid(&selection)
                && self.ops_sent == self.ops_done;
            let prior = completion.was_running;
            let outcome = completion.outcome;
            let baseline = restart
                .then(|| {
                    self.manager
                        .regeneration_restart_baseline(&selection.instance_id)
                })
                .flatten();
            drop(completion.target);
            key = match outcome {
                Outcome::Updated if baseline.is_some() => {
                    let (incarnation, previous_seq, previous_launch_number) =
                        baseline.expect("restart baseline");
                    if self.manager.start(&selection.instance_id).is_ok() {
                        self.regeneration_restart = Some(RegenerationRestart {
                            selection,
                            incarnation,
                            previous_seq,
                            previous_launch_number,
                            deadline: Instant::now() + SUPERVISORS_WAIT,
                        });
                        Key::RegenerateRestarting
                    } else {
                        Key::RegenerateRestartFailed
                    }
                }
                Outcome::Updated if prior => Key::RegenerateRestartSkipped,
                Outcome::Updated => Key::RegenerateUpdated,
                Outcome::Rejected => Key::RegenerateRejected,
                Outcome::NotStarted if prior => Key::RegenerateStoppedNotRun,
                Outcome::NotStarted => Key::RegenerateRejected,
                Outcome::Failed => Key::RegenerateFailed,
                Outcome::Unknown => Key::RegenerateUnknown,
                Outcome::StopUnconfirmed => Key::RegenerateStopUnconfirmed,
            };
        }
        if open && !self.quit_asked() {
            dialog::connect_notice(key);
        }
        self.refresh();
    }

    fn check_regeneration_restart(&mut self) {
        let Some(restart) = &self.regeneration_restart else {
            return;
        };
        let selection = &restart.selection;
        if self.quit_asked()
            || !self.admin_target_valid(selection)
            || dialog::admin_selection(selection.generation).as_ref() != Some(selection)
        {
            self.regeneration_restart = None;
            return;
        }
        let status = self
            .manager
            .statuses()
            .into_iter()
            .find(|item| item.id == selection.instance_id);
        let outcome = match status {
            Some(item)
                if item.snapshot.seq > restart.previous_seq
                    && item.incarnation == restart.incarnation
                    && item.snapshot.state == crate::state::ServerState::Running
                    && item
                        .snapshot
                        .launch
                        .is_some_and(|launch| launch.number > restart.previous_launch_number)
                    && matches!(item.applied, crate::manager::AppliedSettings::Confirmed(_)) =>
            {
                Some(Key::RegenerateRestarted)
            }
            Some(item)
                if item.snapshot.seq > restart.previous_seq
                    && item.incarnation == restart.incarnation
                    && matches!(item.snapshot.state, crate::state::ServerState::Error(_)) =>
            {
                Some(Key::RegenerateRestartFailed)
            }
            _ if Instant::now() >= restart.deadline => Some(Key::RegenerateRestartFailed),
            _ => None,
        };
        if let Some(key) = outcome {
            self.regeneration_restart = None;
            dialog::connect_notice(key);
        }
    }

    fn copy_connect(&mut self, text: &str) {
        // The isolated scenario has no access to the user's clipboard.
        let success = if fault::enabled() {
            !fault::take(Fault::ConnectCopyFailed)
                && (text == "a".repeat(64)
                    || text == "b".repeat(64)
                    || text.starts_with("http://127.0.0.1:"))
        } else {
            copy_text(self.hwnd, text).is_ok()
        };
        dialog::connect_notice(if success {
            Key::ConnectCopied
        } else {
            Key::OpCopyFailed
        });
    }

    fn settle_connect(&mut self) {
        use crate::connect::TokenOutcome;
        use dialog::ConnectAction;
        if self.token_flight.is_none() {
            return;
        }
        self.take_controller_end();
        let Some(flight) = &self.token_flight else {
            return;
        };
        let result = match flight.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => TokenOutcome::ControllerEnded,
            Err(TryRecvError::Empty) => return,
        };
        let Some(TokenFlight {
            context, action, ..
        }) = self.token_flight.take()
        else {
            return;
        };
        let selection = &context.selection;
        let generation = selection.generation;
        if self.dialog.phase() != (DialogPhase::Open { generation })
            || !dialog::connect_result_current(
                dialog::connect_context(generation).as_ref(),
                &context,
            )
            || !self.admin_target_valid(selection)
            || self.ops_sent != self.ops_done
            || self.admin_tracker.pending().is_some()
            || self.delete_flight.is_some()
            || !self
                .manager
                .deletion_gate()
                .token_allowed(&selection.instance_id)
            || !self
                .manager
                .statuses()
                .iter()
                .any(|s| s.id == selection.instance_id && s.snapshot.generation == context.running)
        {
            if dialog::connect_context(generation).as_ref() == Some(&context) {
                dialog::clear_connect();
                dialog::connect_notice(Key::TokenExpired);
            }
            return;
        }
        let current_approval = match &self.admin_state {
            ApprovalView::Known(report)
                if report.approval == crate::admin::Relation::ThisTarget =>
            {
                report.generation.as_deref()
            }
            _ => None,
        };
        let key = match result {
            TokenOutcome::Found { generation, token }
                if Some(generation.as_str()) == context.approval.as_deref()
                    && Some(generation.as_str()) == current_approval =>
            {
                if action == ConnectAction::Show {
                    dialog::show_token(context, &token);
                } else {
                    self.copy_connect(token.as_str());
                }
                return;
            }
            TokenOutcome::Found { .. } | TokenOutcome::Expired => Key::TokenExpired,
            TokenOutcome::NotIssued => Key::TokenNotIssued,
            TokenOutcome::NotApproved => Key::TokenNotApproved,
            TokenOutcome::TargetMismatch => Key::TokenOtherTarget,
            TokenOutcome::ApprovalUnverified => Key::TokenUnverified,
            TokenOutcome::DeletionBlocked => Key::TokenPendingDeletion,
            TokenOutcome::Unavailable => Key::TokenUnavailable,
            TokenOutcome::Invalid => Key::TokenInvalid,
            TokenOutcome::Io => Key::TokenIo,
            TokenOutcome::ControllerEnded => Key::DialogControllerEnded,
        };
        dialog::clear_connect();
        dialog::connect_notice(key);
    }

    /// A selection carries its own monotonically changing epoch from the dialog, so A-B-A never
    /// makes an earlier status current again. Only one status is sent; a later selection replaces
    /// the desired target instead of adding another queued request.
    fn on_admin_selection(&mut self, generation: u64) {
        if self.dialog.phase() != (DialogPhase::Open { generation }) {
            return;
        }
        let selection = dialog::admin_selection(generation);
        if self.admin_selection != selection {
            self.admin_selection = selection;
            self.admin_state = if self.admin_tracker.has_controller_ended() {
                ApprovalView::Unknown
            } else {
                ApprovalView::Unchecked
            };
            self.admin_recheck = self.admin_selection.is_some();
        }
        self.maybe_admin_status();
        self.refresh();
    }

    fn maybe_admin_status(&mut self) {
        if self.regeneration_flight.is_some()
            || !self.admin_recheck
            || self.admin_tracker.pending().is_some()
            || self.admin_tracker.has_controller_ended()
        {
            return;
        }
        let Some(selection) = self.admin_selection.clone() else {
            return;
        };
        if self.dialog.phase()
            != (DialogPhase::Open {
                generation: selection.generation,
            })
        {
            return;
        }
        if !self.admin_target_valid(&selection) {
            return;
        }
        self.admin_recheck = false;
        self.send_admin(selection, AdminOp::Status);
    }

    fn recover_orphan_intent(&mut self, generation: u64) {
        let Some(ask) = dialog::take_orphan_recovery(generation) else {
            return;
        };
        if self.quit_asked()
            || self.dialog.phase() != (DialogPhase::Open { generation })
            || self.ops_sent != self.ops_done
            || self.admin_change_in_progress()
            || self.orphan_recovery_flight.is_some()
        {
            return;
        }
        if !dialog::orphan_recovery_matches_current(generation, &ask.instance_id) {
            self.refresh();
            return;
        }
        let id = ask.instance_id;
        let Some(controller) = self.controller.as_ref().filter(|state| {
            state.settings_invalid.is_none() && state.present && state.settings.is_some()
        }) else {
            return;
        };
        let Some(target) = self.manager.begin_orphan_recovery(&id) else {
            self.refresh();
            return;
        };
        let Some(request_id) = self.ops_sent.checked_add(1) else {
            return;
        };
        let request = AdminRequest {
            id: request_id,
            origin: generation,
            op: AdminOp::Forget,
            instance_id: id.clone(),
            vault_path: None,
        };
        let request = crate::controller::OrphanRecoveryRequest {
            forget: request,
            revision: controller.revision,
            target,
            cancel: self.admin_cancel.clone(),
        };
        if self
            .ops
            .as_ref()
            .is_some_and(|ops| send_op(ops, Op::RecoverOrphan(request)))
        {
            self.ops_sent = request_id;
            self.orphan_recovery_flight = Some((generation, id));
            self.log(&format!(
                "orphan_recovery_started instance={}",
                self.orphan_recovery_flight.as_ref().unwrap().1
            ));
        }
        self.refresh();
    }

    fn take_dialog_admin(&mut self, generation: u64) {
        // R2-04: the dialog's phase is read first, and only this generation's request is taken
        // (`take_admin`): an event of another generation leaves another's request, its lock and
        // its acknowledgement as they are. A request of a dialog no longer open is taken and
        // never sent (acknowledged to its own generation only: nothing else is waiting then).
        let open = self.dialog.phase() == (DialogPhase::Open { generation });
        let Some(ask) = dialog::take_admin(generation) else {
            return;
        };
        // UI event diagnostics: the input whose decision asked for this request, carried to the
        // operation it becomes (`op_enqueue`'s `cause_input` with the request's id). Taken only
        // now that this generation's request was taken (R2-04): an event of another generation
        // leaves the input of this one's request where it is.
        let _cause = crate::diag::enabled().then(|| {
            let input = crate::diag::take_ask_input(generation);
            crate::diag_event!(
                "admin_ask_taken",
                "generation" => crate::diag::V::U(generation),
                "cause_input" => crate::diag::V::I(input.map_or(-1, |i| i as i64)),
                "open" => crate::diag::V::B(open),
            );
            crate::diag::SendCause::set(input)
        });
        self.admin_dispatch_ack = self.admin_dispatch_ack.saturating_add(1);
        let selected = self.admin_selection.as_ref();
        let same = selected.is_some_and(|now| {
            now.instance_id == ask.instance_id
                && now.saved_target == ask.saved_target
                && now.revision == ask.revision
                && now.epoch == ask.selection_epoch
        });
        if !open
            || !same
            || !self.admin_target_valid(selected.expect("same requires a selection"))
            || self.admin_tracker.pending().is_some()
            || self.regeneration_flight.is_some()
        {
            self.log("admin_not_sent reason=stale_or_busy");
            self.refresh();
            return;
        }
        let selection = selected.cloned().expect("same requires a selection");
        let op = match ask.action {
            AdminAction::Status => AdminOp::Status,
            AdminAction::Approve => AdminOp::Approve,
            AdminAction::Withdraw => AdminOp::Withdraw,
            AdminAction::Delete => AdminOp::Forget,
            AdminAction::Regenerate => return,
        };
        if op == AdminOp::Approve && !dialog::admin_grant_target_matches(generation, &ask) {
            self.log("admin_not_sent reason=draft_target_changed");
            self.refresh();
            return;
        }
        if op == AdminOp::Forget
            && (self.delete_flight.is_some()
                || self.manager.deletions_unavailable()
                || !dialog::delete_target_matches(generation, &ask))
        {
            self.log("delete_not_sent reason=stale_or_busy");
            self.refresh();
            return;
        }
        self.send_admin(selection, op);
        self.refresh();
    }

    fn send_admin(&mut self, selection: AdminSelection, op: AdminOp) {
        if op.changes_state() {
            dialog::clear_connect();
        }
        let vault = op.names_a_vault().then(|| selection.saved_target.clone());
        let request = match self.admin_tracker.begin(
            selection.generation,
            op,
            selection.instance_id.clone(),
            vault,
        ) {
            Ok(request) => request,
            Err(reason) => {
                self.log(&format!("admin_not_sent reason={reason:?}"));
                return;
            }
        };
        if let Err(reason) = request.encode() {
            self.admin_tracker.reject_unsent(&request);
            self.log(&format!("admin_not_sent reason={reason:?}"));
            if op == AdminOp::Status {
                self.admin_state = ApprovalView::Failed(format!("{reason:?}"));
            } else {
                self.record_admin_report(
                    AdminReport {
                        request,
                        outcome: AdminOutcome::NotStarted(NotStarted::Request(reason)),
                    },
                    Some(selection.saved_target.clone()),
                );
            }
            return;
        }
        // The UI's fixed selection is checked again immediately before queueing. The controller
        // checks the revision and saved target again when this queued operation actually runs.
        if !self.admin_target_valid(&selection) {
            self.admin_tracker.reject_unsent(&request);
            self.log("admin_not_sent reason=settings_changed");
            if op == AdminOp::Status {
                self.admin_state = ApprovalView::Failed("settings_changed".into());
            } else {
                self.record_admin_report(
                    AdminReport {
                        request,
                        outcome: AdminOutcome::NotStarted(NotStarted::SettingsChanged),
                    },
                    Some(selection.saved_target.clone()),
                );
            }
            return;
        }
        let operation = if op == AdminOp::Forget {
            let Some(target) = self.manager.deletion_target(&selection.instance_id) else {
                self.admin_tracker.reject_unsent(&request);
                self.log("delete_not_sent reason=target_unavailable");
                return;
            };
            Op::Delete(DeleteRequest {
                forget: request.clone(),
                revision: selection.revision,
                saved_target: selection.saved_target.clone(),
                target,
                cancel: self.admin_cancel.clone(),
            })
        } else {
            Op::Admin(request.clone(), selection.revision)
        };
        let sent = self.ops.as_ref().is_some_and(|ops| send_op(ops, operation));
        if sent {
            self.admin_tracker.mark_sent(&request);
            if op == AdminOp::Forget {
                self.delete_flight = Some(request.clone());
                self.delete_last = None;
            }
            if op.changes_state() && fault::enabled() {
                *self
                    .probes
                    .admin_request
                    .lock()
                    .expect("admin request probe") = Some(request.clone());
            }
            self.admin_flight = Some(selection);
            self.ops_sent += 1;
            if op == AdminOp::Status {
                self.admin_state = ApprovalView::Checking;
            } else {
                self.admin_state = ApprovalView::Unchecked;
            }
            self.log(&format!(
                "admin_sent id={} op={:?} instance={}",
                request.id, op, request.instance_id
            ));
        } else {
            self.admin_tracker.controller_ended();
            self.admin_flight = None;
            if op == AdminOp::Status {
                self.admin_state = ApprovalView::Failed("controller_queue_closed".into());
            } else {
                self.record_admin_report(
                    AdminReport {
                        request: request.clone(),
                        outcome: AdminOutcome::NotStarted(NotStarted::ControllerEnded),
                    },
                    Some(selection.saved_target.clone()),
                );
            }
            self.log("admin_not_sent reason=controller_queue_closed");
        }
    }

    fn settle_delete(&mut self, report: DeleteReport) {
        if self.delete_flight.as_ref() != Some(&report.request) {
            return;
        }
        self.delete_flight = None;
        if report.outcome.settings_removed() {
            self.deleted_ids.insert(report.request.instance_id.clone());
        }
        self.log(&format!(
            "delete_done id={} instance={} outcome={:?}",
            report.request.id, report.request.instance_id, report.outcome,
        ));
        self.delete_last = Some(report);
    }

    fn settle_admin(&mut self, report: &AdminReport) {
        let origin = match self.dialog.phase() {
            DialogPhase::Open { generation } => Some(generation),
            _ => None,
        };
        // The tracker correlates the complete request, including id, operation, instance and
        // target. The transport separately correlates the Native Host's wire response.
        let delivery = self.admin_tracker.deliver(report, origin);
        if delivery == Delivery::Stale {
            return;
        }
        let flight = self.admin_flight.take();
        if report.request.op == AdminOp::Status {
            if !self.admin_tracker.has_controller_ended()
                && flight.as_ref() == self.admin_selection.as_ref()
            {
                self.admin_state = match &report.outcome {
                    AdminOutcome::Answered(AdminResult::Status(status)) => {
                        ApprovalView::Known(status.clone())
                    }
                    AdminOutcome::Unknown(_) => ApprovalView::Unknown,
                    AdminOutcome::Answered(AdminResult::Failed { code, .. }) => {
                        ApprovalView::Failed(code.clone())
                    }
                    _ => ApprovalView::Failed("status_unavailable".into()),
                };
            }
        } else {
            self.record_admin_report(
                report.clone(),
                flight
                    .as_ref()
                    .map(|selection| selection.saved_target.clone()),
            );
            if report.outcome.may_have_changed(report.request.op) {
                self.admin_state = if self.admin_tracker.has_controller_ended() {
                    ApprovalView::Unknown
                } else {
                    ApprovalView::Unchecked
                };
            }
            if !self.admin_tracker.has_controller_ended()
                && self
                    .admin_selection
                    .as_ref()
                    .is_some_and(|now| now.instance_id == report.request.instance_id)
            {
                self.admin_recheck = true;
            }
        }
        crate::diag_event!(
            "admin_result_received",
            "corr" => crate::diag::V::U(report.request.id),
            "outcome" => crate::diag::V::W(outcome_word(&report.outcome)),
        );
        self.log(&format!(
            "admin_done id={} delivery={delivery:?} outcome={:?}",
            report.request.id, report.outcome
        ));
        self.maybe_admin_status();
    }

    /// The result of the save in flight arrived with the operations thread's state (`report`),
    /// after that state was taken (a save that took is a new reading, handed to the manager like a
    /// reload: `applied`). The result goes to the dialog of the save's generation only; a dialog
    /// that asked to close once it took (OK) is closed now. The manager has the saved settings
    /// whatever became of the dialog.
    /// The save `id`, if this UI took its result as not known because the operations thread's end
    /// was read (from `done`) before its report, which the thread sent first, was taken from the
    /// channel. Its real result may then still come (once: it is replaced by it).
    fn late_unknown(&self, id: u64) -> Option<InFlight> {
        match &self.saved {
            Some(SaveDone {
                generation,
                view:
                    SaveView::Done {
                        id: unknown,
                        outcome: crate::settings::SaveOutcome::Unknown,
                        ..
                    },
            }) if *unknown == id && self.saving.is_none() && self.controller_ended.is_some() => {
                Some(InFlight {
                    generation: *generation,
                    id,
                    close_after: false,
                })
            }
            _ => None,
        }
    }

    fn settle_save(&mut self, report: &crate::controller::SaveReport, applied: bool) {
        let Some(flight) = self
            .saving
            .filter(|flight| flight.id == report.id)
            .or_else(|| self.late_unknown(report.id))
        else {
            return;
        };
        self.saving = None;
        let took = report.outcome == crate::settings::SaveOutcome::Saved;
        self.log(&format!(
            "save_done id={} generation={} outcome={:?} applied={applied}",
            report.id, flight.generation, report.outcome
        ));
        self.saved = Some(SaveDone {
            generation: flight.generation,
            view: SaveView::Done {
                id: report.id,
                outcome: report.outcome.clone(),
                applied,
            },
        });
        if took
            && flight.close_after
            && self.dialog.phase()
                == (DialogPhase::Open {
                    generation: flight.generation,
                })
            && self.dialog.close_asked(flight.generation)
        {
            self.log(&format!(
                "dialog_close reason=saved generation={}",
                flight.generation
            ));
            self.destroy_dialog(flight.generation);
        }
        if !flight.close_after || !took {
            self.maybe_admin_status();
        }
    }

    /// Asks for the dialog of `generation` to be destroyed: posted, so that its procedure runs
    /// outside the UI's borrow. If the post fails it is destroyed here (the procedure borrows
    /// nothing, `dialog`), and what became of the window is looked at at once: a report of its end
    /// may not come. A posted destruction that is lost, or a `DestroyWindow` that fails, is seen by
    /// the watch timer (the window still there while closing) and done again.
    fn destroy_dialog(&mut self, generation: u64) {
        dialog::clear_connect();
        if self.post_destroy(generation) {
            return;
        }
        let done = dialog::destroy(generation);
        self.log(&format!(
            "dialog_destroy_direct generation={generation} ok={done} alive={}",
            dialog::is_alive(generation)
        ));
        self.reconcile_dialog(false);
    }

    /// Posts the destruction of the dialog of `generation`. False when the post failed.
    fn post_destroy(&self, generation: u64) -> bool {
        if fault::take(Fault::DestroyPostLost) {
            true // self-test: "posted", and never arrives
        } else if fault::take(Fault::DestroyPostFail) {
            false
        } else {
            self.post(WM_DIALOG_DESTROY, generation as WPARAM)
        }
    }

    /// Puts the dialog's phase in line with its window (see the module notes): a window that is
    /// gone counts as destroyed, one that exists as made, whatever was reported; a creation lost on
    /// its way is scheduled again; a window that stays while closing is destroyed again. `tick`:
    /// the watch timer's call (only it decides that something posted is lost). Operations are never
    /// accepted again while a window of the dialog exists.
    fn reconcile_dialog(&mut self, tick: bool) {
        if self.tray.is_none() || dialog::creating() {
            return; // finished; or a creation runs and its window is not to be judged yet
        }
        // A window the phase is not about (made for a request that is gone): destroyed, and
        // operations wait for it like for any other dialog window.
        let mut changed = false;
        if let Some(window) = dialog::current_generation() {
            let phase = self.dialog.phase();
            if self.dialog.stray(window) {
                changed = self.dialog.phase() != phase; // adopted as closing: drawn below
                self.log(&format!("dialog_destroy reason=stray generation={window}"));
                // The same request as any destruction (posted; R2-F3), never this function again:
                // if even the post fails it is destroyed here once, and looked at on the next pass.
                if !self.post_destroy(window) {
                    dialog::destroy(window);
                }
            }
        }
        let Some(generation) = self.dialog.generation() else {
            if changed {
                self.refresh();
            }
            return;
        };
        let seen = match self.dialog.phase() {
            DialogPhase::Requested { .. } => dialog::seen(generation),
            _ if dialog::is_alive(generation) => DialogSeen::Alive,
            _ => DialogSeen::Gone,
        };
        match self.dialog.reconcile(seen, tick) {
            DialogFix::Nothing => {
                if changed {
                    self.refresh();
                }
                return;
            }
            DialogFix::Opened(g) => self.log(&format!(
                "dialog_opened generation={g} recovered=report_lost"
            )),
            DialogFix::Closed(g) => self.log(&format!("dialog_gone generation={g} seen={seen:?}")),
            DialogFix::Rescheduled(g) => {
                self.log(&format!("dialog_create_lost generation={g} reason=not_run"))
            }
            DialogFix::Dropped(g) => self.log(&format!(
                "dialog_request_dropped generation={g} reason=create_lost"
            )),
            DialogFix::DestroyAgain(g) => {
                self.log(&format!("dialog_destroy_retry generation={g}"));
                self.destroy_dialog(g);
            }
            DialogFix::BackToOpen(g) => self.log(&format!(
                "dialog_close_failed generation={g} shown_open=true"
            )),
        }
        self.refresh();
    }

    /// Sets or kills the watch timer as needed: while the dialog is not closed, and while the quit
    /// runs. A `SetTimer` that fails is tried again at the next change (the quit does not depend on
    /// it: the quit thread wakes the window again by itself).
    fn update_watch(&mut self) {
        // A save in flight is watched too (review round 1, S2C4-11): its result is drained and its
        // thread's end found even if the dialog went meanwhile.
        let wanted = self.tray.is_some()
            && (self.dialog.phase() != DialogPhase::Closed
                || self.quitting
                || self.saving.is_some());
        if wanted == self.watch_armed {
            return;
        }
        if !wanted {
            self.stop_timer(WATCH_TIMER);
            self.watch_armed = false;
            crate::diag_event!("watch_timer_stopped");
            return;
        }
        let armed =
            !fault::take(Fault::WatchTimerFail) && self.start_timer(WATCH_TIMER, WATCH_INTERVAL_MS);
        crate::diag_event!("watch_timer_armed", "ok" => crate::diag::V::B(armed));
        if armed {
            self.watch_armed = true;
            self.watch_failed = false;
        } else if !self.watch_failed {
            self.watch_failed = true;
            self.log("watch_timer_failed");
        }
    }

    /// The watch timer: everything in the channel is handled (whether or not its wake-up came), the
    /// dialog is reconciled as a tick, and a request that waits is looked at again.
    fn on_watch_tick(&mut self) {
        self.draining = "watch_timer";
        self.drain();
        self.draining = "wake";
        if self.tray.is_none() {
            return;
        }
        self.check_menu_close();
        if self.tray.is_none() {
            return;
        }
        self.reconcile_dialog(true);
        // The operations thread's end is looked for here too (review round 1, S2C3-04): its notice
        // may never come; what it said on `done` is there. Drawn (and offered to the dialog) once.
        if self.controller_end_seen() {
            self.log("operations_thread_end_seen via=watch_timer");
            self.refresh();
        }
        // A save the dialog asked for whose notice was lost (Slice 2C-4): taken here.
        if let Some(generation) = dialog::save_waiting() {
            self.log(&format!(
                "save_asked_found via=watch_timer generation={generation}"
            ));
            self.take_dialog_save(generation);
        }
        if let Some(generation) = dialog::admin_waiting() {
            self.take_dialog_admin(generation);
        }
        self.check_regeneration_restart();
        self.try_open_dialog();
        self.update_watch();
    }

    fn store_dialog_probe(&self) {
        self.probes
            .dialog_phase
            .store(dialog_phase_code(self.dialog.phase()), Ordering::SeqCst);
    }

    /// Posts one of our own messages to our window. False when Windows refused it.
    fn post(&self, message: u32, wparam: WPARAM) -> bool {
        // SAFETY: a message to our own window; never waits.
        unsafe { PostMessageW(self.hwnd, message, wparam, 0) != 0 }
    }

    /// A click on one of an instance's items (already known to be of the menu now shown).
    fn instance_act(&mut self, id: &str, op: InstanceOp) {
        if self.quit_asked() || !self.quit_gate.accepts_operations() {
            return;
        }
        if self.refused_for_dialog(&format!("action={op:?} instance={id}")) {
            return;
        }
        self.log(&format!("action={op:?} instance={id}"));
        if !matches!(
            op,
            InstanceOp::CopyEndpoint | InstanceOp::CopyId | InstanceOp::CopyTokenFile
        ) {
            self.copy_failed = false;
        }
        let refused = match op {
            InstanceOp::Start => self.manager.start(id).err(),
            InstanceOp::Stop => self.manager.stop(id).err(),
            InstanceOp::Restart => self.manager.restart(id).err(),
            InstanceOp::CopyEndpoint | InstanceOp::CopyId | InstanceOp::CopyTokenFile => {
                self.copy(id, op);
                None
            }
        };
        if let Some(refusal) = refused {
            self.log(&format!("refused={refusal:?} instance={id}"));
        }
        self.refresh();
    }

    /// Copies an endpoint, an id or the token file's location (its path, never its content).
    fn copy(&mut self, id: &str, op: InstanceOp) {
        let Some(instance) = self
            .last_view
            .as_ref()
            .and_then(|view| view.instances.iter().find(|i| i.id == id))
        else {
            self.log("copy ignored instance_unknown");
            return;
        };
        let text = match op {
            InstanceOp::CopyEndpoint => instance.endpoint.clone(),
            InstanceOp::CopyId => instance.id.clone(),
            _ => instance.token_file.clone(),
        };
        self.copy_failed = copy_text(self.hwnd, &text).is_err();
        self.log(&format!("copy {op:?} ok={}", !self.copy_failed));
    }

    fn settings_note(&self) -> SettingsNote {
        match self.manager.settings_error() {
            Some(code) => SettingsNote::Invalid {
                code,
                kept: self.manager.has_loaded(),
            },
            None => SettingsNote::InForce,
        }
    }

    /// The operations thread as the dialog says it: still reading the file, reading it, or ended.
    fn controller_health(&self) -> ControllerHealth {
        if self.controller_ended.is_some() {
            ControllerHealth::Ended
        } else if self.controller.is_none() {
            ControllerHealth::Reading
        } else {
            ControllerHealth::Live
        }
    }

    /// What the settings dialog shows, made from `statuses` (one reading of the manager, the one
    /// the menu is drawn from in the same refresh, review round 1), the settings file's state, and
    /// whether the operations thread still reads it. No secret is in it (`dialog_model`).
    fn dialog_snapshot(&self, statuses: Vec<Status>, generation: u64) -> DialogSnapshot {
        let statuses = self.visible_statuses(statuses);
        let mut snapshot = dialog_model::snapshot(
            statuses,
            self.settings_note(),
            self.controller_health(),
            self.manager.has_loaded(),
        );
        snapshot.edit = self.edit_source(generation);
        snapshot.revision = self.controller.as_ref().map_or(0, |state| state.revision);
        snapshot.deletions_available = !self.manager.deletions_unavailable();
        snapshot.deleting = self.delete_flight.is_some() && self.controller_ended.is_none();
        snapshot.deletion = self
            .delete_last
            .as_ref()
            .filter(|report| report.request.origin == generation)
            .cloned();
        let settings_usable = self.controller.as_ref().is_some_and(|state| {
            state.settings_invalid.is_none() && state.present && state.settings.is_some()
        }) && self.manager.settings_error().is_none();
        snapshot.orphan_ids = if settings_usable {
            self.manager.orphan_intents()
        } else {
            Vec::new()
        };
        snapshot.orphan_recovery = self
            .controller
            .as_ref()
            .and_then(|state| state.orphan_recovery.clone().map(|report| *report))
            .filter(|report| report.origin == generation);
        snapshot.orphan_recovery_busy = self
            .orphan_recovery_flight
            .as_ref()
            .is_some_and(|(origin, _)| *origin == generation);
        snapshot.orphan_recovery_id = self
            .orphan_recovery_flight
            .as_ref()
            .filter(|(origin, _)| *origin == generation)
            .map(|(_, id)| id.clone());
        let shown = self
            .admin_selection
            .as_ref()
            .and_then(|selection| self.admin_last.get(&selection.instance_id))
            .map_or((None, None), AdminSlot::shown);
        snapshot.admin = AdminView {
            instance_id: self.admin_selection.as_ref().map(|s| s.instance_id.clone()),
            target: self
                .admin_selection
                .as_ref()
                .map(|s| s.saved_target.clone()),
            revision: self.admin_selection.as_ref().map(|s| s.revision),
            selection_epoch: self.admin_selection.as_ref().map(|s| s.epoch),
            state: self.admin_state.clone(),
            last: shown.0.map(|record| record.report.clone()),
            last_target: shown.0.and_then(|record| record.saved_target.clone()),
            attempt: shown.1.map(|record| record.report.clone()),
            busy: self.regeneration_flight.is_some()
                || !self.admin_tracker.has_controller_ended()
                    && self.admin_tracker.pending().is_some(),
            changing: self.regeneration_flight.is_some()
                || !self.admin_tracker.has_controller_ended()
                    && self
                        .admin_tracker
                        .pending()
                        .is_some_and(|request| request.op.changes_state()),
            controller_ended: self.admin_tracker.has_controller_ended()
                || self.controller_ended.is_some(),
            dispatch_ack: self.admin_dispatch_ack,
        };
        snapshot
    }

    fn visible_statuses(&self, mut statuses: Vec<Status>) -> Vec<Status> {
        statuses.retain(|status| {
            status.hold != Some(crate::manager::Hold::Removed)
                || !self.deleted_ids.contains(&status.id)
        });
        statuses
    }

    /// What the dialog of `generation` may edit and save (Slice 2C-4): the operations thread's
    /// last valid reading and whether there was a file then (the basis of a draft); whether a
    /// save may be asked for; and this generation's save, if any (another generation's never).
    fn edit_source(&self, generation: u64) -> EditSource {
        let controller = self.controller.as_ref();
        let basis = controller.and_then(|state| {
            state.settings.as_ref().map(|settings| {
                if state.present {
                    crate::settings::Disk::Present(settings.clone())
                } else {
                    crate::settings::Disk::Missing
                }
            })
        });
        let file_usable = controller.is_some_and(|state| state.settings_invalid.is_none())
            && self.manager.settings_error().is_none();
        let save_unknown =
            self.manager.settings_error().as_deref() == Some(crate::controller::SAVE_UNKNOWN);
        let writable = dialog_model::writable(
            self.quit_asked(),
            self.controller_health(),
            save_unknown,
            file_usable,
            basis.as_ref(),
        );
        let save = dialog_model::view_for(
            generation,
            self.saving.map(|flight| (flight.generation, flight.id)),
            self.saved
                .as_ref()
                .map(|done| (done.generation, &done.view)),
        );
        EditSource {
            basis,
            writable,
            save,
        }
    }

    /// Whether the operations thread is seen to have ended now (and was not before): read without
    /// losing it for the quit (`take_controller_end`). Review round 1 (S2C3-04): the end changes what
    /// the dialog says, whether its notice came or the watch timer found it.
    fn controller_end_seen(&mut self) -> bool {
        let before = self.controller_ended.is_some();
        self.take_controller_end();
        !before && self.controller_ended.is_some()
    }

    /// Offers the open dialog what it shows now (`statuses`: this refresh's one reading), and tells
    /// it (a posted notice, handled outside this borrow) when that changed; while the dialog
    /// closes, nothing is offered any more.
    fn offer_dialog(&mut self, statuses: Vec<Status>) {
        match self.dialog.phase() {
            DialogPhase::Open { generation } => {
                let snapshot = self.dialog_snapshot(statuses, generation);
                if dialog::offer(generation, snapshot).is_none() {
                    return; // what it shows already
                }
                crate::diag_event!("dialog_offer", "generation" => crate::diag::V::U(generation));
                let posted = if fault::take(Fault::RefreshPostLost) {
                    true // self-test: "posted", and never arrives
                } else {
                    self.post(WM_DIALOG_REFRESH, generation as WPARAM)
                };
                if !posted {
                    // The watch timer puts it on the window.
                    self.log(&format!(
                        "dialog_refresh_post_failed generation={generation}"
                    ));
                }
            }
            // Made with the latest snapshot when its creation runs (`dialog_create_due`).
            DialogPhase::Requested { .. } => {}
            DialogPhase::Closing { .. } | DialogPhase::Closed => dialog::withdraw(),
        }
    }

    fn inputs(&self, instances: Vec<Status>) -> Inputs {
        let controller = self.controller.as_ref();
        let settings_note = self.settings_note();
        Inputs {
            instances,
            settings_note,
            deletions_unavailable: self.manager.deletions_unavailable(),
            autostart_setting: controller
                .map_or(Settings::default().autostart, |c| c.autostart_setting),
            autostart: controller.map_or(crate::autostart::Autostart::Unreadable, |c| c.autostart),
            last_error: controller.and_then(|c| c.last_error),
            copy_failed: self.copy_failed,
            quitting: self.quitting,
            dialog: self.dialog.shown(),
            app_dir: self.app_dir.clone(),
        }
    }

    /// Builds the menu again when the instances changed, and shows it from the next popup on. The
    /// menu it replaces is kept for a while: a popup still open on it keeps valid handles, and its
    /// clicks carry an older build number and are ignored.
    fn rebuild_if_needed(&mut self, view: &View) {
        if self.manager.layout() == self.built_layout {
            return;
        }
        let stage = menu_stage();
        if !stage.may_rebuild() {
            // Its handles are in use by the menu's modal loop, or a click it posted is not handled
            // yet: rebuilt once that is done.
            if !self.rebuild_deferred {
                self.rebuild_deferred = true;
                self.probes.deferred.fetch_add(1, Ordering::SeqCst);
                self.log(&format!(
                    "menu_rebuild_deferred menu_open={} stage={stage:?}",
                    stage == MenuStage::Open
                ));
            }
            return;
        }
        self.rebuild_deferred = false;
        let build = self.build + 1;
        let Ok((menu, items)) = build_menu(self.lang, &view.instances, build) else {
            self.log("menu_rebuild_failed");
            return;
        };
        if let Some(tray) = &self.tray {
            tray.set_menu(Some(Box::new(menu.clone())));
        }
        // No menu is open (checked above): the one replaced last time is in nobody's hands and
        // goes now; the one replaced now stays until the next rebuild.
        let old = std::mem::replace(&mut self.menu, menu);
        self.retired_menu = Some(old);
        self.items = items;
        self.build = build;
        self.probes.build.store(build, Ordering::SeqCst);
        self.built_layout = self.manager.layout();
        self.last_view = None; // every item is new: apply the whole view
        self.log(&format!(
            "menu_built build={build} instances={}",
            view.instances.len()
        ));
    }

    fn refresh(&mut self) {
        self.store_dialog_probe();
        // One reading of the instances (one critical section of the manager's board) for the
        // menu, the probes and the settings dialog alike (review round 1, S2C3-03).
        let statuses = self.visible_statuses(self.manager.statuses());
        let view = view(&self.inputs(statuses.clone()), self.lang);
        *self.probes.statuses.lock().expect("statuses") = statuses.clone();
        self.rebuild_if_needed(&view);
        if self.last_view.as_ref() == Some(&view) {
            // Still re-assert the check mark: a click flipped it without changing the view.
            self.items.autostart.set_checked(view.autostart_checked);
        } else {
            self.items.apply(&view);
            self.log(&format!(
                "view icon={:?} tooltip={:?} start_all={} stop_all={} autostart_checked={} note={:?} quit={} settings_dialog={}",
                view.icon,
                view.tooltip,
                view.start_all,
                view.stop_all,
                view.autostart_checked,
                view.autostart_note,
                view.quit,
                view.settings_dialog
            ));
            for instance in &view.instances {
                let before = self
                    .last_view
                    .as_ref()
                    .and_then(|last| last.instances.iter().find(|i| i.id == instance.id));
                if before != Some(instance) {
                    self.log(&format!(
                        "view_instance instance={} start={} stop={} restart={} note={:?}",
                        instance.id, instance.start, instance.stop, instance.restart, instance.note
                    ));
                }
            }
            // A new state to draw: the retries start over.
            self.drawing.new_state();
            self.last_view = Some(view);
        }
        // The icon and tooltip are drawn (or drawn again) whether or not the view changed: an
        // earlier draw may have been refused by the shell.
        self.draw(false);
        // The settings dialog shows the same state (Slice 2C-3), from the same reading.
        self.offer_dialog(statuses);
        self.update_watch();
    }

    /// Draws what the latest view asks for and is not yet drawn, and sets the retry timer as the
    /// result says. `from_timer`: the retry timer fired (a timer repeats until killed, so it is
    /// killed before this and set again if another retry is wanted).
    fn draw(&mut self, from_timer: bool) {
        let Some((icon, tooltip)) = self
            .last_view
            .as_ref()
            .map(|view| (view.icon, view.tooltip.clone()))
        else {
            return;
        };
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let drawn = self
            .drawing
            .draw(&mut RealPort(tray), icon, &tooltip, from_timer);
        self.probes.render_ok.store(drawn.current, Ordering::SeqCst);
        self.probes
            .render_gave_up
            .store(self.drawing.has_given_up(), Ordering::SeqCst);
        if drawn.outcome.icon_error {
            self.log("icon_update_failed");
        }
        if drawn.outcome.tooltip_error {
            self.log("tooltip_update_failed");
        }
        if drawn.gave_up {
            self.log("render_gave_up");
        }
        match drawn.timer {
            Timer::Arm => {
                // Not set: no retry follows; a new state or a new taskbar draws again.
                if !self.start_timer(RETRY_TIMER, RETRY_INTERVAL_MS) {
                    self.log("render_retry_timer_failed");
                }
            }
            Timer::Cancel => self.stop_timer(RETRY_TIMER),
            Timer::Leave => {}
        }
    }

    /// Sets (or replaces) a timer on our window. `false` when Windows refused it (`SetTimer`
    /// returned 0): then it never fires.
    fn start_timer(&self, id: usize, interval_ms: u32) -> bool {
        // SAFETY: a timer on our own window; setting it again with the same id replaces it.
        unsafe { SetTimer(self.hwnd, id, interval_ms, None) != 0 }
    }

    fn stop_timer(&self, id: usize) {
        // SAFETY: as above; killing a timer that is not set is harmless.
        unsafe { KillTimer(self.hwnd, id) };
    }

    /// The retry timer fired: one retry (counted by `Drawing`, at most `RETRY_MAX`).
    fn on_retry_timer(&mut self) {
        self.stop_timer(RETRY_TIMER);
        if self.quitting {
            return;
        }
        self.log("render_retry");
        self.draw(true);
    }

    /// The shell created its taskbar again (Explorer restarted): the icon was removed, and the
    /// icon's own window re-adds its copy. Nothing is known to be drawn now: draw the latest state
    /// with a fresh set of retries, and once more shortly after in case the icon's window re-added
    /// its copy after we drew.
    fn on_taskbar_created(&mut self) {
        if self.quitting {
            return;
        }
        self.log("taskbar_created");
        self.drawing.new_taskbar();
        self.draw(false);
        // Not set: the draw just done stands; only the later re-draw is missed.
        if !self.start_timer(SETTLE_TIMER, SETTLE_DELAY_MS) {
            self.log("settle_timer_failed");
        }
    }

    fn on_settle_timer(&mut self) {
        self.stop_timer(SETTLE_TIMER);
        if self.quitting {
            return;
        }
        self.drawing.settle();
        self.draw(false);
    }

    /// Quit: stop accepting operations, ask every supervisor to stop its server and end (all at
    /// once), and hand the waiting to a helper thread: the supervisors' stops, side by side and
    /// bounded by `SUPERVISORS_WAIT`, and the operations thread finishing what it had already
    /// accepted (each write saved, or restored and verified). Only when the helper reports does the
    /// icon go. The UI thread itself waits for nothing, so the message loop keeps running meanwhile
    /// and the stops are shown as they are reported.
    fn begin_quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.token_flight = None;
        self.regeneration_flight = None;
        self.regeneration_restart = None;
        self.orphan_recovery_flight = None;
        self.quit_began = Some(Instant::now());
        self.probes.quitting.store(true, Ordering::SeqCst);
        // From here no click or script is delivered to this thread any more (the sender refuses).
        self.wake.gate().quitting();
        close_operations(&self.admin_cancel, &mut self.ops);
        let supervisors = self.manager.begin_quit();
        // The settings dialog (Slice 2C-2): a request that waits is dropped, a dialog that is shown
        // goes (nothing of it is saved), and none is shown again. Its destruction is posted, so the
        // supervisors' stop below is not held up by it; `finish_now` destroys whatever is left.
        match self.dialog.quit() {
            DialogQuit::Nothing => {}
            DialogQuit::Cancelled => self.log("dialog_request_cancelled reason=quit"),
            DialogQuit::Destroy(generation) => {
                self.log(&format!(
                    "dialog_destroy reason=quit generation={generation}"
                ));
                self.destroy_dialog(generation);
            }
        }
        // Nothing is offered to the dialog any more: no file picker is opened from now on, and the
        // result of an open one is not used; an open one is asked to close from now on, bounded
        // (Slice 2C-4, review round 1).
        dialog::withdraw();
        self.watch_picker(Instant::now() + PICKER_WAIT);
        if menu_open() {
            // A menu left open would offer what no longer applies.
            // SAFETY: closes the menu shown by this thread, if any.
            unsafe { EndMenu() };
        }
        self.stop_timer(RETRY_TIMER);
        self.stop_timer(SETTLE_TIMER);
        self.log("quit_begin");
        self.log(&format!("quit_supervisors count={}", supervisors.len()));
        self.refresh();
        let done = match self.controller_ended.take() {
            // Its end was already seen (while the settings dialog waited for it): handed on as it
            // was, so the quit reports it exactly as it would have.
            Some(ended) => ended_receiver(ended),
            None => self
                .controller_done
                .take()
                .unwrap_or_else(|| mpsc::channel().1),
        };
        let (wake, log) = (self.wake.clone(), self.log.clone());
        let receipt = Arc::clone(&self.quit_receipt);
        // Keep ownership here until the helper exists. A failed spawn must not run Supervisor's
        // joining Drop on the UI thread.
        let (handoff, incoming) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("quit".into())
            .spawn(move || {
                let Ok(supervisors) = incoming.recv() else {
                    return;
                };
                let report = await_quit(
                    move || finish_all(supervisors, Instant::now() + SUPERVISORS_WAIT),
                    &done,
                    crate::quit::CONTROLLER_WAIT,
                );
                if fault::take(Fault::QuitDoneWakeLost) {
                    fault::arm(Fault::WakeLost, fault::QUIT_WAKES_LOST);
                    append_log(&log, "quit_done_wake_lost injected=true");
                }
                if fault::take(Fault::QuitDoneWakesAllLost) {
                    // Self-test: the wake-ups already posted (the operations thread's end) are
                    // handled first, so that the report is the one whose wake-ups are all lost.
                    std::thread::sleep(Duration::from_millis(500));
                    fault::arm(Fault::WakeLost, fault::ALWAYS);
                    append_log(&log, "quit_done_wakes_all_lost injected=true");
                }
                wake.send(Msg::QuitDone(report));
                // F-05: the report is in the channel; its wake-up may be lost. The window is woken
                // again until the UI has taken the report, a bounded number of times, with no timer
                // needed. A wake-up with nothing new to handle is harmless; none after the close.
                for _ in 0..QUIT_NUDGES {
                    std::thread::sleep(QUIT_NUDGE_INTERVAL);
                    if receipt.taken() {
                        return;
                    }
                    if !wake.gate().nudge() {
                        return; // the window is going: whatever closed it ends the process
                    }
                }
                // R2-F2: the UI never took the report. The quit ends here, as an incomplete one:
                // nothing is destroyed from this thread (a menu's or a window's handles may be in
                // use); the process ends, and the job objects end whatever still runs. Decided
                // under the receipt's lock, so the UI can neither have taken the report nor take
                // it meanwhile.
                receipt.unless_taken(|| {
                    append_log(&log, &format!("quit_done {}", report.describe()));
                    append_log(&log, "quit_incomplete reason=ui_unresponsive");
                    append_log(&log, "exit=incomplete");
                    std::process::exit(EXIT_QUIT_INCOMPLETE);
                });
            });
        if spawned.is_err() {
            self.abandon(None, "quit_helper_unavailable");
        }
        if let Err(_unsent) = handoff.send(supervisors) {
            self.abandon(None, "quit_helper_unavailable");
        }
    }

    /// The quit's report arrived: the icon goes now, or once an open menu has closed (NEW-1).
    fn finish(&mut self, report: QuitReport) {
        // SAFETY (closure): closes the menu shown by this thread, if any.
        let (step, asked) =
            self.quit_gate
                .report(report, menu_stage(), || unsafe { EndMenu() } != 0);
        match step {
            QuitStep::Finish(report) => self.finish_now(report),
            QuitStep::Wait => {
                // The icon (and its window, the owner of the open menu) goes only once the menu's
                // modal loop has ended; `EndMenu`'s result proves nothing either way.
                self.log(&format!(
                    "quit_waits_for_menu end_menu_ok={}",
                    asked.unwrap_or(false)
                ));
                // R3-1: a wait no timer bounds would never end: abandoned at once instead.
                let armed = self.start_timer(MENU_CLOSE_TIMER, MENU_CLOSE_WAIT_MS);
                if let QuitStep::Abandon(report) = self.quit_gate.armed(armed) {
                    self.abandon(Some(report), "menu_close_timer_failed");
                }
            }
            QuitStep::Abandon(report) => self.abandon(Some(report), "menu_close_timeout"),
            QuitStep::Nothing => self.log("quit_done_again ignored"),
        }
    }

    fn finish_now(&mut self, report: QuitReport) {
        self.log(&format!("quit_done {}", report.describe()));
        if !report.is_clean() {
            self.log("quit_incomplete");
        }
        self.quit_report = Some(report);
        // The senders' handle goes first: nothing can post to this window once it is destroyed.
        self.wake.gate().close();
        self.stop_timer(WATCH_TIMER);
        self.stop_timer(MENU_WATCH_TIMER);
        self.watch_armed = false;
        // A settings dialog whose posted destruction has not run yet (the session's end pumps no
        // window messages) goes now, before its owner: no menu loop runs (that is why we are
        // here), and its procedure borrows nothing, so destroying it under this borrow is safe.
        if dialog::destroy_current() {
            self.log("dialog_destroyed_at_finish");
        }
        if let Some(tray) = &self.tray {
            if SUBCLASSED.swap(false, Ordering::SeqCst) {
                // SAFETY: removes our own subclass from the icon's window, which still exists
                // (it is destroyed with the icon just below); once only.
                unsafe {
                    RemoveWindowSubclass(
                        tray.window_handle(),
                        Some(menu_loop_proc),
                        MENU_LOOP_SUBCLASS_ID,
                    )
                };
            }
        }
        self.tray = None; // removes the icon
                          // Slice 2C-4: the dialog's file picker is open (its modal loop runs this thread, below this
                          // handler): neither the dialog nor this window (its owner) is destroyed under it. The
                          // picker is asked to close; once it returned, the dialog and this window go (`dialog`),
                          // and this window's WM_DESTROY ends the message loop as ever.
        if dialog::destroy_owner_after_picker(self.hwnd) {
            self.log("finish_waits_for_the_file_picker");
            // Bounded by the deadline set when the quit (or the session's end) began, never a new
            // one (review round 1, S2C4-07): a picker that cannot be closed (a box of its own the
            // person must answer, ...) never holds the tray; it ends as an incomplete quit.
            let deadline = *self.picker_deadline.get_or_insert_with(Instant::now);
            if Instant::now() >= deadline {
                self.abandon(Some(report), "file_picker_open");
            } else if !self.start_picker_timer(deadline) {
                self.abandon(Some(report), "file_picker_timer_failed");
            }
            return;
        }
        // SAFETY: our own window, destroyed on our own thread.
        unsafe { DestroyWindow(self.hwnd) };
    }

    fn start_picker_timer(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        let interval = left.as_millis().clamp(1, u128::from(PICKER_RETRY_MS)) as u32;
        self.start_timer(PICKER_WAIT_TIMER, interval)
    }

    /// The quit (or the session's end) began while the dialog's file picker is open (review round
    /// 1, S2C4-07 and -10b): its closing is asked for from now on, side by side with the
    /// supervisors' and the operations thread's ends, until `deadline` (an absolute time: a later
    /// call only ever brings it nearer). The picker's window may not exist yet: its Cancel is asked
    /// again on every tick.
    fn watch_picker(&mut self, deadline: Instant) {
        if !dialog::picker_open() {
            return;
        }
        let deadline = self
            .picker_deadline
            .map_or(deadline, |earlier| earlier.min(deadline));
        self.picker_deadline = Some(deadline);
        if !self.start_picker_timer(deadline) {
            self.log("picker_timer_failed");
        }
    }

    /// The picker watch's tick: nothing more once the picker returned; else its Cancel is asked
    /// again, and past the deadline a quit whose last step waits for it ends as an incomplete one
    /// (7), destroying nothing under the picker's loop (the system frees its windows, the job
    /// objects end whatever still runs; every supervisor was already waited for). Before that last
    /// step, the step itself sees the deadline passed.
    fn on_picker_tick(&mut self) {
        if !dialog::retry_close_picker() {
            self.stop_timer(PICKER_WAIT_TIMER);
            self.picker_deadline = None;
            return; // it returned: the window is going in order
        }
        if let (Some(deadline), Some(report)) = (self.picker_deadline, self.quit_report) {
            if Instant::now() >= deadline {
                self.abandon(Some(report), "file_picker_open");
            }
            if !self.start_picker_timer(deadline) {
                self.abandon(Some(report), "file_picker_timer_failed");
            }
        }
    }

    /// Logoff or shutdown: try the same orderly quit, but never wait longer than `SESSION_END_WAIT`
    /// counted from `received`, when the session's end was first announced (one handled late,
    /// after a borrow, gets no more time: R2-F3). Once only.
    fn end_session(&mut self, received: Instant) {
        if self.session_ended {
            return;
        }
        self.session_ended = true;
        let until = received + SESSION_END_WAIT;
        self.begin_quit();
        self.draining = "session_end";
        // A file picker is waited for within the session's own bound, never more (S2C4-07).
        self.watch_picker(until);
        while self.tray.is_some() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.rx.recv_timeout(left) {
                Ok(msg) if Instant::now() < until => self.handle(msg),
                _ => break,
            }
        }
        self.log(&format!(
            "session_end_done waited_ms={}",
            received.elapsed().as_millis()
        ));
        // Still waiting for a menu that was not seen to close: the session's bound is the
        // deadline (no further message pump here).
        if let QuitStep::Abandon(report) = self.quit_gate.deadline() {
            self.abandon(Some(report), "session_end_menu_open");
        }
        if self.tray.is_some() {
            self.abandon(None, "session_end_deadline");
        }
    }

    fn probe(&mut self) {
        let Some(tray) = &self.tray else {
            self.log("probe icon=none");
            return;
        };
        let present = |tray: &TrayIcon| tray.rect().is_some();
        let before = present(tray);
        // The message Explorer broadcasts when the taskbar is (re)created: the icon must be added
        // again by itself. It is sent to the tray's own window only, never to other programs'.
        let message = TASKBAR_CREATED.load(Ordering::SeqCst);
        // SAFETY: a registered message sent to our own tray window.
        unsafe { SendMessageW(tray.window_handle(), message, 0, 0) };
        std::thread::sleep(Duration::from_millis(300));
        let after = present(tray);
        self.log(&format!(
            "probe icon_rect_before={before} icon_rect_after_taskbar_created={after}"
        ));
    }

    /// Self-test fault injection: the shell loses the icon. The icon's `uID` is private to its
    /// crate, so the ids its counter hands out are tried one by one against its window
    /// (`NIM_DELETE` of an id that does not exist does nothing).
    fn inject_icon_loss(&mut self) {
        let Some(tray) = &self.tray else {
            self.probes
                .icon_loss
                .store(ICON_LOSS_FAILED, Ordering::SeqCst);
            self.log("inject_icon_loss removed=false no_icon");
            return;
        };
        let hwnd = tray.window_handle() as HWND;
        let mut removed = false;
        for id in 0..1024u32 {
            // SAFETY: a zeroed NOTIFYICONDATAW with only the size, window and id set, which is all
            // NIM_DELETE reads; the window is the tray's own.
            let done = unsafe {
                let mut data: NOTIFYICONDATAW = std::mem::zeroed();
                data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                data.hWnd = hwnd;
                data.uID = id;
                Shell_NotifyIconW(NIM_DELETE, &data) != 0
            };
            if done {
                removed = true;
                break;
            }
        }
        let rect = tray.rect().is_some();
        // A deletion the shell refused (some non-interactive desktops do) means the fault was not
        // injected: the self-test must not go on to check what a refusing shell would show.
        self.probes.icon_loss.store(
            if removed {
                ICON_LOSS_DONE
            } else {
                ICON_LOSS_FAILED
            },
            Ordering::SeqCst,
        );
        self.log(&format!(
            "inject_icon_loss removed={removed} icon_rect_after={rect}"
        ));
    }

    /// Self-test: what Explorer broadcasts to every top-level window when it creates the taskbar.
    /// The icon's window gets it synchronously; ours is posted (we are inside our own handler).
    fn simulate_taskbar_created(&mut self) {
        let message = TASKBAR_CREATED.load(Ordering::SeqCst);
        let Some(tray) = &self.tray else { return };
        // SAFETY: a registered message to the tray's own window and to ours, nobody else's.
        unsafe {
            SendMessageW(tray.window_handle(), message, 0, 0);
            PostMessageW(self.hwnd, message, 0, 0);
        }
        self.log("simulate_taskbar_created sent");
    }
}

/// Puts `text` on the clipboard as Unicode text. Plain text only: an endpoint, an id or a path.
fn copy_text(hwnd: HWND, text: &str) -> io::Result<()> {
    let mut units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let bytes = units.len() * std::mem::size_of::<u16>();
    // SAFETY: the clipboard is opened for our own window and closed on every path; the memory is
    // allocated movable, filled while locked, and either handed to the clipboard (which then owns
    // it) or freed here.
    let outcome = unsafe {
        if OpenClipboard(hwnd) == 0 {
            Err(io::Error::last_os_error())
        } else {
            let result = (|| {
                if EmptyClipboard() == 0 {
                    return Err(io::Error::last_os_error());
                }
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
                if memory.is_null() {
                    return Err(io::Error::last_os_error());
                }
                // The error of the failed call is read before anything else can overwrite it (the
                // `GlobalFree` that follows sets its own).
                let target = GlobalLock(memory) as *mut u16;
                if target.is_null() {
                    let error = GetLastError();
                    GlobalFree(memory);
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
                std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
                GlobalUnlock(memory);
                // CF_UNICODETEXT
                if SetClipboardData(13, memory).is_null() {
                    let error = GetLastError();
                    GlobalFree(memory);
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
                Ok(())
            })();
            CloseClipboard();
            result
        }
    };
    units.fill(0);
    std::hint::black_box(units);
    outcome
}

/// The real icon behind the `TrayPort` the renderer draws through.
struct RealPort<'a>(&'a mut TrayIcon);

impl TrayPort for RealPort<'_> {
    fn set_icon(&mut self, kind: IconKind) -> Result<(), String> {
        let icon =
            Icon::from_rgba(icon_rgba(kind), ICON_SIZE, ICON_SIZE).map_err(|e| e.to_string())?;
        self.0.set_icon(Some(icon)).map_err(|e| e.to_string())
    }

    fn set_tooltip(&mut self, text: &str) -> Result<(), String> {
        self.0.set_tooltip(Some(text)).map_err(|e| e.to_string())
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_WAKE => {
            // Inside another of the UI's handlers (a message Windows sent while it ran): asked
            // again once that has returned, so nothing stays in the queue unhandled (Slice 2C-2).
            if with_ui(Ui::drain).is_err() {
                post_again(hwnd, msg, wparam, lparam);
            }
            0
        }
        WM_MENU_CLOSED => {
            // `lparam`: which ended loop it is for (R2-F1).
            if wparam == 0 {
                // One hop more: behind whatever the ended loop posted (a click's command).
                let posted = if fault::take(Fault::MenuHop1Lost) {
                    true // self-test: "posted", and never arrives
                } else if fault::take(Fault::MenuHop1Fail) {
                    false
                } else {
                    // SAFETY: a message to our own window.
                    unsafe { PostMessageW(hwnd, WM_MENU_CLOSED, 1, lparam) != 0 }
                };
                if !posted {
                    // The watch over this end settles it (set again if it could not be set).
                    MENU_HOP_FAILED.store(true, Ordering::SeqCst);
                    if !arm_menu_watch(hwnd) {
                        menu_close_unconfirmed_now_or_later();
                    }
                }
                return 0;
            }
            if with_ui(|ui| ui.on_menu_closed(lparam as u64)).is_err() {
                post_again(hwnd, msg, wparam, lparam);
            }
            0
        }
        // The settings dialog (Slice 2C-2). The UI decides under its borrow; the window is made,
        // destroyed or raised after the borrow ended, because Windows calls the dialog procedure
        // from inside those calls.
        WM_DIALOG_CREATE => {
            let generation = wparam as u64;
            match with_ui(|ui| ui.dialog_create_due(generation)) {
                Err(()) => post_again(hwnd, msg, wparam, lparam),
                Ok(Some(Some(lang))) => {
                    // SAFETY: our own window, which destroys the dialog before itself
                    // (`finish_now`); no borrow is held here.
                    let made = unsafe { dialog::create(hwnd, generation, lang) };
                    // Self-test: the report is lost; what became of the window is in `dialog`.
                    let lost = fault::take(if made {
                        Fault::CreatedEventLost
                    } else {
                        Fault::CreateFailedEventLost
                    });
                    if !lost {
                        let event = if made {
                            EVENT_CREATED
                        } else {
                            EVENT_CREATE_FAILED
                        };
                        deliver_dialog_event(hwnd, generation, event);
                    }
                }
                Ok(_) => {}
            }
            0
        }
        WM_DIALOG_DESTROY => {
            dialog::destroy(wparam as u64);
            0
        }
        WM_DIALOG_FRONT => {
            dialog::front(wparam as u64);
            0
        }
        WM_DIALOG_REFRESH => {
            // Only the window of that generation, only with an offer for it (Slice 2C-3): a notice
            // of an earlier dialog, or one that comes after the offer was withdrawn, does nothing.
            dialog::sync(wparam as u64);
            0
        }
        WM_DIALOG_EVENT => {
            deliver_dialog_event(hwnd, wparam as u64, lparam);
            0
        }
        WM_PROBE_MENU => {
            probe_menu_loop();
            0
        }
        WM_TIMER => {
            // UI event diagnostics: how long a watch tick takes, all of it (no clock when off).
            let tick_started =
                (wparam == WATCH_TIMER && crate::diag::enabled()).then(std::time::Instant::now);
            // Inside another handler it is dropped: every one of these timers fires again.
            let _ = with_ui(|ui| match wparam {
                RETRY_TIMER => ui.on_retry_timer(),
                SETTLE_TIMER => ui.on_settle_timer(),
                MENU_CLOSE_TIMER => ui.on_menu_close_deadline(),
                WATCH_TIMER => ui.on_watch_tick(),
                MENU_WATCH_TIMER => ui.check_menu_close(),
                PICKER_WAIT_TIMER => ui.on_picker_tick(),
                _ => {}
            });
            if wparam == WATCH_TIMER {
                // Outside the borrow: the dialog shows the latest offer even if its notice was
                // lost (Slice 2C-3). Nothing when it shows it already, or nothing is offered.
                dialog::sync_current();
                if let Some(generation) = dialog::current_generation() {
                    let _ = with_ui(|ui| ui.sync_dialog_admin_selection(generation));
                }
            }
            if let Some(started) = tick_started {
                crate::diag::watch_tick(started.elapsed().as_micros() as u64);
            }
            0
        }
        message if message != 0 && message == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            let _ = with_ui(Ui::on_taskbar_created);
            0
        }
        // A close request (Alt+F4 sent to the window, a task manager's polite close, a program
        // sending `WM_CLOSE`) is the same orderly quit as the menu's, never the default handling
        // (that destroys the window while the gate is still open). Asking twice is harmless.
        WM_CLOSE => {
            if with_ui(Ui::begin_quit).is_err() {
                // Inside another handler (R2-F3): kept, and carried out directly once the borrow
                // ended (`with_ui`), never left to a post that could fail.
                ask_quit_later(None);
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            // `wparam` 0: the session's end was called off; nothing to do.
            if wparam != 0 {
                let received = Instant::now();
                if with_ui(|ui| ui.end_session(received)).is_err() {
                    // Inside another handler (R2-F3): kept with the time it came, and carried out
                    // first once the borrow ended, within the same bound from that time.
                    ask_quit_later(Some(received));
                }
            }
            0
        }
        WM_DESTROY => {
            // Never while the dialog's file picker is open (Slice 2C-4, review round 1, P1): it
            // owns the dialog that owns the picker. Counted if it is, for the log.
            dialog::note_destroy();
            // Whatever destroyed the window, nothing may post to its handle from here on.
            GATE.with(|gate| {
                if let Ok(gate) = gate.try_borrow() {
                    if let Some(gate) = gate.as_ref() {
                        gate.close();
                    }
                }
            });
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: the default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Runs `f` on the UI. `Err` while the UI is borrowed (this message was sent to us from inside one
/// of its handlers): the caller keeps its message (`post_again`), and it is posted once the
/// outermost borrow has ended, here. `Ok(None)`: the UI is gone (after the loop).
fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Result<Option<R>, ()> {
    let result = UI.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => Ok(slot.as_mut().map(f)),
        Err(_) => Err(()),
    });
    if result.is_ok() {
        run_pending_quit();
        flush_deferred();
    }
    result
}

thread_local! {
    /// Messages that found the UI borrowed, each kept once, posted when the borrow ends.
    static DEFERRED: RefCell<Vec<(usize, u32, WPARAM, LPARAM)>> = const { RefCell::new(Vec::new()) };
    /// A menu loop's end that nothing can confirm, seen while the UI was borrowed (R2-F1).
    static PENDING_MENU_UNCONFIRMED: Cell<bool> = const { Cell::new(false) };
    /// A close that found the UI borrowed, to carry out when the borrow ends (R2-F3).
    static PENDING_CLOSE: Cell<bool> = const { Cell::new(false) };
    /// The session's end that found the UI borrowed: when it was first announced.
    static PENDING_SESSION_END: Cell<Option<Instant>> = const { Cell::new(None) };
    /// A quit was asked for: from then on no operation and no start, whatever is handled before
    /// the quit itself begins. Never reset.
    static QUIT_ASKED: Cell<bool> = const { Cell::new(false) };
}

/// A close (`None`) or the session's end (when it came) that found the UI borrowed: recorded, the
/// senders refuse operations from now on, and it is carried out as soon as the borrow ends.
fn ask_quit_later(session_end: Option<Instant>) {
    QUIT_ASKED.with(|asked| asked.set(true));
    match session_end {
        Some(received) => PENDING_SESSION_END.with(|pending| {
            // The first announcement counts: a repeated one gets no more time.
            if pending.get().is_none() {
                pending.set(Some(received));
            }
        }),
        None => PENDING_CLOSE.with(|pending| pending.set(true)),
    }
    GATE.with(|gate| {
        if let Ok(gate) = gate.try_borrow() {
            if let Some(gate) = gate.as_ref() {
                gate.quitting();
            }
        }
    });
    CLOSE_ADMISSIONS.with(|close| {
        if let Some(close) = close.borrow().as_ref() {
            close();
        }
    });
}

#[cfg(test)]
#[test]
fn a_deferred_session_end_closes_admission_and_keeps_its_first_deadline() {
    let cancel = CancelToken::default();
    let token = cancel.clone();
    CLOSE_ADMISSIONS.with(|slot| *slot.borrow_mut() = Some(Box::new(move || token.cancel())));
    let first = Instant::now();
    ask_quit_later(Some(first));
    assert!(cancel.is_cancelled());
    ask_quit_later(Some(first + Duration::from_secs(1)));
    assert_eq!(PENDING_SESSION_END.with(Cell::get), Some(first));
}

/// Tells the UI that nothing can confirm the latest menu loop's end: now, or (if the UI is
/// borrowed) as soon as the borrow ends, never dropped.
fn menu_close_unconfirmed_now_or_later() {
    if with_ui(Ui::menu_close_unconfirmed).is_err() {
        PENDING_MENU_UNCONFIRMED.with(|pending| pending.set(true));
    }
}

/// Carries out a quit kept while the UI was borrowed: the session's end first (it has a bound),
/// else the close. Each once (`begin_quit` and `end_session` are once only as well).
fn run_pending_quit() {
    if PENDING_MENU_UNCONFIRMED.with(Cell::take) {
        let _ = with_ui(Ui::menu_close_unconfirmed);
    }
    if let Some(received) = PENDING_SESSION_END.with(Cell::take) {
        PENDING_CLOSE.with(|pending| pending.set(false));
        let _ = with_ui(|ui| {
            ui.log("session_end_deferred");
            ui.end_session(received)
        });
    } else if PENDING_CLOSE.with(Cell::take) {
        let _ = with_ui(|ui| {
            ui.log("close_deferred");
            ui.begin_quit()
        });
    }
}

/// Keeps a message to our own window that found the UI borrowed. It is posted again only once the
/// borrow has ended (`with_ui`), never at once: in a nested loop under the borrow (which the borrow
/// contract forbids) posting at once would spin, flood the queue and starve the timers.
fn post_again(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    let entry = (hwnd as usize, msg, wparam, lparam);
    DEFERRED.with(|deferred| {
        if let Ok(mut deferred) = deferred.try_borrow_mut() {
            if !deferred.contains(&entry) {
                deferred.push(entry);
            }
        }
    });
}

/// Hands on the kept messages once the borrow ended, unless the window is closing (its gate closed:
/// nothing may post to it any more). Each is posted once, never again in a loop; what makes up for
/// one whose post fails (R2-F3):
/// - `WM_WAKE`: not posted at all, the channel is drained here directly (no order to keep);
/// - `WM_MENU_CLOSED`: the watch over that loop's end (set again; if it cannot be, a dialog request
///   waiting for it is dropped, `Ui::menu_close_unconfirmed`); the menu's own lifetime rules stay;
/// - the dialog's messages (`WM_DIALOG_*`): the reconciliation and the watch timer (a creation not
///   run is scheduled again, a window gone or made is seen);
/// - `WM_CLOSE` and `WM_ENDSESSION` are never kept here: they are carried out directly
///   (`run_pending_quit`); the quit's own report has the quit thread's nudges and bound.
fn flush_deferred() {
    let pending = DEFERRED.with(|deferred| {
        deferred
            .try_borrow_mut()
            .map(|mut deferred| std::mem::take(&mut *deferred))
            .unwrap_or_default()
    });
    if pending.is_empty() {
        return;
    }
    let open = GATE.with(|gate| {
        gate.try_borrow()
            .ok()
            .and_then(|gate| gate.as_ref().map(|gate| !gate.is_closed()))
            .unwrap_or(false)
    });
    if !open {
        return;
    }
    let mut drain_now = false;
    let mut lost = Vec::new();
    for (hwnd, msg, wparam, lparam) in pending {
        if msg == WM_WAKE {
            drain_now = true;
            continue;
        }
        // SAFETY: our own window, alive while its gate is open (the gate closes before it goes,
        // on this thread); never waits.
        let posted = !fault::take(Fault::DeferredPostFail)
            && unsafe { PostMessageW(hwnd as HWND, msg, wparam, lparam) } != 0;
        if !posted {
            lost.push(msg);
        }
    }
    if drain_now || !lost.is_empty() {
        let _ = with_ui(|ui| {
            for message in lost {
                ui.on_deferred_lost(message);
            }
            if drain_now {
                ui.drain();
            }
        });
    }
}

/// Sets the watch over the latest menu loop's end on our window (R2-F1). False when `SetTimer`
/// failed (recorded: with a lost notice too, nothing can confirm that end).
fn arm_menu_watch(owner: HWND) -> bool {
    // SAFETY: a timer on our own window; setting it again replaces it.
    let armed = !fault::take(Fault::MenuWatchTimerFail)
        && unsafe { SetTimer(owner, MENU_WATCH_TIMER, MENU_WATCH_INTERVAL_MS, None) } != 0;
    MENU_WATCH_FAILED.store(!armed, Ordering::SeqCst);
    armed
}

/// Hands a report of the dialog's window to the UI, now or (if the UI is borrowed) once its
/// handler has returned: never dropped.
fn deliver_dialog_event(hwnd: HWND, generation: u64, event: isize) {
    if with_ui(|ui| ui.on_dialog_event(generation, event)).is_err() {
        post_again(hwnd, WM_DIALOG_EVENT, generation as WPARAM, event);
    }
}

/// The tray's subclass of the icon's window: `TrackPopupMenu` (called by `tray-icon` for a click
/// on the icon) sends its owner `WM_ENTERMENULOOP` when its modal loop begins and
/// `WM_EXITMENULOOP` when it ends. `data` is our own window's handle.
unsafe extern "system" fn menu_loop_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    match msg {
        WM_ENTERMENULOOP => {
            set_menu_stage(menu_stage().entered());
            MENU_LOOPS_ENTERED.fetch_add(1, Ordering::SeqCst);
        }
        WM_EXITMENULOOP => {
            // The loop's own end: the only proof that it ended (R2-F1). Its notice names it, and
            // a watch is set in case the notice is lost.
            set_menu_stage(menu_stage().exited());
            let exit = MENU_LOOPS_EXITED.fetch_add(1, Ordering::SeqCst) + 1;
            let owner = data as HWND;
            let watched = arm_menu_watch(owner);
            let posted = if fault::take(Fault::MenuHop0Lost) {
                true // self-test: "posted", and never arrives
            } else if fault::take(Fault::MenuHop0Fail) {
                false
            } else {
                // SAFETY: a message to our own window, which outlives this subclass (`Ui::finish`).
                unsafe { PostMessageW(owner, WM_MENU_CLOSED, 0, exit as LPARAM) != 0 }
            };
            MENU_HOP_FAILED.store(!posted, Ordering::SeqCst);
            if !posted && !watched {
                // Nothing can confirm this end: a dialog request waiting for it is not left
                // waiting. (Outside the UI's borrow: the menu loop runs outside it.)
                menu_close_unconfirmed_now_or_later();
            }
        }
        WM_NCDESTROY => {
            // The icon's window goes (whatever destroyed it): our subclass goes with it, once,
            // before the chain's own handling of the message.
            if SUBCLASSED.swap(false, Ordering::SeqCst) {
                // SAFETY: our own subclass of this window, still alive during WM_NCDESTROY.
                unsafe { RemoveWindowSubclass(hwnd, Some(menu_loop_proc), MENU_LOOP_SUBCLASS_ID) };
            }
        }
        _ => {}
    }
    // SAFETY: the next handler of the chain (muda's subclass, then the icon's own procedure).
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Self-test: shows the current menu exactly as `tray-icon` does for a click on the icon (owned by
/// the icon's window), and returns when it is closed (`Msg::CloseMenuProbe`). Called from the
/// window procedure, not inside the UI's borrow: the loop dispatches our messages meanwhile.
fn probe_menu_loop() {
    let target = UI.with(|cell| {
        cell.try_borrow().ok().and_then(|slot| {
            slot.as_ref().and_then(|ui| {
                ui.tray
                    .as_ref()
                    .map(|tray| (ui.popup_handle(), tray.window_handle(), ui.log.clone()))
            })
        })
    });
    let Some((menu, owner, log)) = target else {
        return;
    };
    let mut cursor = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    // SAFETY: the menu and its owner are the tray's own and alive for the call; `TPM_RETURNCMD`
    // makes a selection the return value, so nothing is sent as a command.
    let shown = unsafe {
        GetCursorPos(&mut cursor);
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(owner);
        let result = TrackPopupMenu(
            menu as _,
            TPM_RETURNCMD,
            cursor.x,
            cursor.y,
            0,
            owner,
            std::ptr::null(),
        );
        PostMessageW(owner, 0, 0, 0);
        result
    };
    append_log(
        &log,
        &format!(
            "probe menu_loop returned={shown} entered={} exited={} open_now={}",
            MENU_LOOPS_ENTERED.load(Ordering::SeqCst),
            MENU_LOOPS_EXITED.load(Ordering::SeqCst),
            menu_open()
        ),
    );
}

/// Dropped when the operations thread ends (or with its closure, when it cannot be started): tells
/// the UI (F-01). It holds the thread's `done` sender until `serve` takes it, and drops it (if
/// still held) before it tells: so `done` has said how the thread ended, or is disconnected, before
/// the notice is sent, whatever the order its owner's fields are dropped in (R2-F4). Sent through
/// the same channel as the thread's reports, so it comes after them.
struct EndNotice {
    wake: Wake,
    done: Option<Sender<ControllerExit>>,
}

impl Drop for EndNotice {
    fn drop(&mut self) {
        drop(self.done.take());
        if fault::take(Fault::ControllerEndedLost) {
            return; // self-test: the notice is lost; the watch timer finds the end (S2C3-04)
        }
        self.wake.send(Msg::ControllerEnded);
    }
}

fn create_window() -> io::Result<HWND> {
    // SAFETY: standard class registration and window creation on this thread; the window is never
    // shown (it exists to receive messages, among them the session-end ones a message-only window
    // does not get).
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class = wide("MemocampusTrayHost");
        let mut description: WNDCLASSEXW = std::mem::zeroed();
        description.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        description.lpfnWndProc = Some(window_proc);
        description.hInstance = instance;
        description.lpszClassName = class.as_ptr();
        RegisterClassExW(&description);
        let name = wide("TaskbarCreated");
        TASKBAR_CREATED.store(RegisterWindowMessageW(name.as_ptr()), Ordering::SeqCst);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("Memocampus Tray").as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(hwnd)
    }
}

/// Opens a file or folder with its default application, without a shell and without a console.
pub struct ShellOpener;

impl Opener for ShellOpener {
    fn open(&mut self, path: &Path) -> io::Result<()> {
        let (verb, target) = (wide("open"), wide(&path.to_string_lossy()));
        // SAFETY: NUL-terminated strings that live for the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as usize;
        if result > 32 {
            Ok(())
        } else {
            Err(io::Error::other("ShellExecute failed"))
        }
    }
}

/// The menu: the tray's own items with fixed ids (`ACTION_IDS`), and a submenu per instance whose
/// items carry `build` and the instance id (`view::instance_item_id`). Only texts come from the
/// catalog; a view fills them in.
pub fn build_menu(lang: Lang, instances: &[InstanceView], build: u64) -> io::Result<(Menu, Items)> {
    let other = |e: tray_icon::menu::Error| io::Error::other(e.to_string());
    let menu = Menu::new();
    let title = MenuItem::with_id("title", t(lang, Key::Title), false, None);
    let item =
        |id: &str, key: Key, enabled: bool| MenuItem::with_id(id, t(lang, key), enabled, None);
    // A view's texts may carry what the user wrote: each goes through `menu_label`.
    let info = |text: &str| MenuItem::new(menu_label(text), false, None);
    let separator = || PredefinedMenuItem::separator();
    let mut built = Vec::new();
    for instance in instances {
        let id = |op: InstanceOp| instance_item_id(build, op, &instance.id);
        let action =
            |op: InstanceOp, text: &str| MenuItem::with_id(id(op), menu_label(text), false, None);
        let items = InstanceItems {
            submenu: Submenu::new(menu_label(&instance.label), true),
            status: info(&instance.status),
            address: info(&instance.address),
            vault: info(&instance.vault),
            note: info(&instance.note),
            id_line: info(&instance.instance_id),
            start: action(InstanceOp::Start, &instance.start_label),
            stop: action(InstanceOp::Stop, &t(lang, Key::InstanceStop)),
            restart: action(InstanceOp::Restart, &t(lang, Key::InstanceRestart)),
            // Shown, not clickable: it is changed in the settings file.
            server_autostart: CheckMenuItem::new(
                t(lang, Key::StartServerAutomatically),
                false,
                instance.server_autostart,
                None,
            ),
            copy_endpoint: action(InstanceOp::CopyEndpoint, &instance.copy_endpoint_label),
            copy_id: action(InstanceOp::CopyId, &t(lang, Key::CopyInstanceId)),
            copy_token_file: action(InstanceOp::CopyTokenFile, &t(lang, Key::CopyTokenFile)),
        };
        let sub = &items.submenu;
        for entry in [
            &items.status,
            &items.address,
            &items.vault,
            &items.note,
            &items.id_line,
        ] {
            sub.append(entry).map_err(other)?;
        }
        sub.append(&separator()).map_err(other)?;
        for entry in [&items.start, &items.stop, &items.restart] {
            sub.append(entry).map_err(other)?;
        }
        sub.append(&items.server_autostart).map_err(other)?;
        sub.append(&separator()).map_err(other)?;
        for entry in [&items.copy_endpoint, &items.copy_id, &items.copy_token_file] {
            sub.append(entry).map_err(other)?;
        }
        built.push((instance.id.clone(), items));
    }
    let items = Items {
        summary: item("summary", Key::StatusChecking, false),
        instances: built,
        start_all: item("start_all", Key::StartAll, false),
        stop_all: item("stop_all", Key::StopAll, false),
        autostart: CheckMenuItem::with_id(
            "autostart",
            t(lang, Key::StartWithWindows),
            false,
            false,
            None,
        ),
        autostart_note: item("autostart_note", Key::AutostartChecking, false),
        repair: item("repair_autostart", Key::RepairAutostart, false),
        settings_dialog: item("settings_dialog", Key::SettingsDialogMenu, false),
        settings_note: item("settings_note", Key::SettingsChecking, false),
        open_settings: item("open_settings", Key::OpenSettings, false),
        reload: item("reload", Key::ReloadSettings, false),
        open_logs: item("open_logs", Key::OpenLogs, false),
        quit: item("quit", Key::Quit, true),
    };
    menu.append(&title).map_err(other)?;
    menu.append(&items.summary).map_err(other)?;
    menu.append(&separator()).map_err(other)?;
    if !items.instances.is_empty() {
        for (_, instance) in &items.instances {
            menu.append(&instance.submenu).map_err(other)?;
        }
        menu.append(&separator()).map_err(other)?;
    }
    menu.append(&items.start_all).map_err(other)?;
    menu.append(&items.stop_all).map_err(other)?;
    menu.append(&separator()).map_err(other)?;
    menu.append(&items.autostart).map_err(other)?;
    menu.append(&items.autostart_note).map_err(other)?;
    menu.append(&items.repair).map_err(other)?;
    menu.append(&separator()).map_err(other)?;
    menu.append(&items.settings_dialog).map_err(other)?;
    menu.append(&items.settings_note).map_err(other)?;
    menu.append(&items.open_settings).map_err(other)?;
    menu.append(&items.reload).map_err(other)?;
    menu.append(&items.open_logs).map_err(other)?;
    menu.append(&separator()).map_err(other)?;
    menu.append(&items.quit).map_err(other)?;
    Ok((menu, items))
}

/// Closes the gate and destroys the window when `run` has to give up before the loop starts.
fn abandon(wake: &Wake, hwnd: HWND) {
    wake.gate().close();
    // SAFETY: our own window, on our own thread.
    unsafe { DestroyWindow(hwnd) };
}

/// Runs the tray until it quits. The exit code: 0 normal, 5 no tray icon could be created, 6 a
/// self-test step failed, 7 the quit did not finish cleanly.
pub fn run(config: UiConfig) -> i32 {
    let log = config.log.clone();
    // The settings dialog's list view and tab control (Slice 2C-3; Common Controls v6 through the
    // executable's manifest). Without them the dialog's creation fails, and says so.
    let classes = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES | ICC_TAB_CLASSES | ICC_STANDARD_CLASSES,
    };
    // SAFETY: registers comctl32's window classes for this process; reads only the struct.
    let registered = unsafe { InitCommonControlsEx(&classes) } != 0;
    append_log(&log, &format!("common_controls={registered}"));
    let hwnd = match create_window() {
        Ok(hwnd) => hwnd,
        Err(_) => {
            append_log(&log, "exit=window_failed");
            return 5;
        }
    };
    let (tx, rx) = mpsc::channel();
    let gate = Gate::new(hwnd as usize, Box::new(WindowPoster));
    GATE.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&gate)));
    let wake = Wake::new(tx, gate);

    // Menu clicks arrive on this thread, inside the tray's own window procedure: forward them.
    let click = wake.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        click.send(Msg::Menu(event.id().0.clone()));
    }));

    // The language of every text, from the Windows user UI language (Japanese, else English). It
    // decides nothing else.
    let lang = Lang::detect();
    append_log(&log, &format!("ui_language={}", lang.code()));
    let (menu, items) = match build_menu(lang, &[], 0) {
        Ok(built) => built,
        Err(_) => {
            append_log(&log, "exit=menu_failed");
            abandon(&wake, hwnd);
            return 5;
        }
    };
    // Load the deletion gate before any settings can spawn a supervisor.
    let manager = InstanceManager::new(
        Box::new(UiSpawner {
            exe: config.mcp_exe.clone(),
            extra_args: config.mcp_args.clone(),
            wake: wake.clone(),
            log: log.clone(),
        }),
        &config.app_dir,
    );
    if manager.deletions_unavailable() {
        append_log(&log, "deletion_intents_unavailable");
    }
    let first = view(
        &Inputs {
            instances: Vec::new(),
            settings_note: SettingsNote::InForce,
            deletions_unavailable: manager.deletions_unavailable(),
            autostart_setting: Settings::default().autostart,
            autostart: crate::autostart::Autostart::Unreadable,
            last_error: None,
            copy_failed: false,
            quitting: false,
            dialog: crate::view::DialogShown::None,
            app_dir: config.app_dir.clone(),
        },
        lang,
    );
    let icon =
        Icon::from_rgba(icon_rgba(first.icon), ICON_SIZE, ICON_SIZE).expect("a 32 x 32 RGBA icon");
    let tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_icon(icon)
        .with_tooltip(&first.tooltip)
        .build()
    {
        Ok(tray) => tray,
        Err(error) => {
            append_log(&log, &format!("exit=no_tray_icon error={error}"));
            abandon(&wake, hwnd);
            return 5;
        }
    };
    append_log(&log, "tray_icon=created");
    // The menu's modal loop is seen through the icon's window, which owns it (module notes).
    // SAFETY: a subclass of the icon's window, on the thread that owns it; our window's handle is
    // its data, and the subclass is removed before the icon goes (`Ui::finish`).
    let subclassed = unsafe {
        SetWindowSubclass(
            tray.window_handle(),
            Some(menu_loop_proc),
            MENU_LOOP_SUBCLASS_ID,
            hwnd as usize,
        )
    } != 0;
    append_log(&log, &format!("menu_loop_watch={subclassed}"));
    if !subclassed {
        // Without seeing the menu's modal loop, a rebuild could destroy handles the loop uses
        // (F-08), and the quit could not know when the icon may go. No limited mode: the tray does
        // not start (NEW-6).
        append_log(&log, "exit=menu_watch_failed");
        drop(tray);
        abandon(&wake, hwnd);
        return 5;
    }
    SUBCLASSED.store(true, Ordering::SeqCst);

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("memocampus-tray.exe"));
    // Slice 2C-5: MCP administration runs the Native Host beside this executable (its full path;
    // none if this one's path is not known), in this tray's application directory.
    let admin_cancel = CancelToken::default();
    let admin_host = exe_beside(&exe);
    let mut controller = Controller::new(
        config.app_dir.clone(),
        exe,
        Box::new(config.registry.clone()),
        Box::new(ShellOpener),
    );
    if let Some(host) = admin_host {
        controller = controller.with_admin(Box::new(ProcessAdmin::new(
            host,
            config.app_dir.clone(),
            admin_cancel.clone(),
        )));
    }
    // Faults are possible only in a self-test run, and only its own code arms them (`fault`).
    if config.selftest {
        fault::enable();
        if config.scenario == Scenario::Start {
            fault::arm(Fault::StartSlow, 1);
            fault::hold(Fault::StartSlow); // released by the self-test (a latch, not a sleep)
            fault::arm(Fault::StartPanic, 1);
        }
        if config.scenario == Scenario::GuiAdminEnd {
            fault::arm(Fault::OperationPanic, 1);
        }
    }
    let (ops_tx, ops_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let ops_wake = wake.clone();
    let product = config.product;
    // Says that the operations thread ended, whatever the way (F-01): dropped at the end of the
    // thread, after `serve` said how on `done`, or with the closure if the thread cannot be started
    // (then `done` is dropped too, and the quit reports the controller as lost, not as finished).
    let ended = EndNotice {
        wake: wake.clone(),
        done: Some(done_tx),
    };
    let _ = std::thread::Builder::new()
        .name("operations".into())
        .spawn(move || {
            let mut ended = ended;
            let done_tx = ended
                .done
                .take()
                .expect("the operations thread's done sender");
            // SAFETY: COM for `ShellExecuteW` on this thread.
            unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            if fault::take(Fault::StartSlow) {
                // Self-test: a slow first run, until the self-test lets it go.
                fault::pause_while_held(Fault::StartSlow, Duration::from_secs(20));
            }
            // `serve` publishes once after its start (the first run and the first reading) and
            // once after each operation: each publication says how many of these it has finished,
            // the start included (F-03).
            let mut published = 0u64;
            serve(
                controller,
                product,
                ops_rx,
                move |state| {
                    published += 1;
                    let fail = if published == 1 {
                        Fault::StartPanic
                    } else {
                        Fault::OperationPanic
                    };
                    if fault::take(fail) {
                        if fail == Fault::OperationPanic {
                            // A slow operation: whatever is asked for meanwhile waits for it,
                            // until the self-test lets it go.
                            fault::pause_while_held(Fault::OperationPanic, Duration::from_secs(20));
                        }
                        panic!("self-test: the operations thread fails"); // caught by `serve`
                    }
                    ops_wake.send(Msg::Controller(state, published));
                },
                done_tx,
            );
        });

    let probes = Arc::new(Probes {
        render_ok: AtomicBool::new(true),
        icon_loss: AtomicU8::new(ICON_LOSS_NONE),
        window: AtomicUsize::new(hwnd as usize),
        ..Probes::default()
    });
    let close_launches = manager.launch_quit_gate();
    let cancel_admin = admin_cancel.clone();
    CLOSE_ADMISSIONS.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            cancel_admin.cancel();
            close_launches();
        }));
    });
    let ui = Ui {
        hwnd,
        lang,
        app_dir: config.app_dir.clone(),
        rx,
        wake: wake.clone(),
        tray: Some(tray),
        menu,
        items,
        build: 0,
        built_layout: 0,
        retired_menu: None,
        rebuild_deferred: false,
        quit_gate: QuitGate::default(),
        drawing: Drawing::new(
            Renderer::created_with(first.icon, &first.tooltip),
            RETRY_MAX,
        ),
        manager,
        ops: Some(ops_tx),
        controller_done: Some(done_rx),
        controller_ended: None,
        // The operations thread's start is the first thing it does (F-03).
        ops_sent: 1,
        ops_done: 0,
        dialog: DialogFlow::default(),
        last_wait: None,
        watch_armed: false,
        watch_failed: false,
        draining: "wake",
        menu_watch: MenuCloseWatch::default(),
        quit_receipt: Arc::new(ReportReceipt::default()),
        admin_cancel,
        admin_tracker: AdminTracker::default(),
        admin_selection: None,
        admin_flight: None,
        token_flight: None,
        regeneration_flight: None,
        regeneration_restart: None,
        admin_state: ApprovalView::Unchecked,
        admin_recheck: false,
        admin_last: HashMap::new(),
        admin_dispatch_ack: 0,
        delete_flight: None,
        delete_last: None,
        orphan_recovery_flight: None,
        deleted_ids: HashSet::new(),
        session_ended: false,
        quit_report: None,
        picker_deadline: None,
        quit_began: None,
        saving: None,
        saved: None,
        controller: None,
        seen_revision: 0,
        started_automatically: false,
        copy_failed: false,
        quitting: false,
        log: log.clone(),
        probes: Arc::clone(&probes),
        last_view: None,
    };
    UI.with(|cell| *cell.borrow_mut() = Some(ui));

    if let Some(seconds) = config.run_seconds {
        let timer = wake.clone();
        let _ = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(seconds));
            timer.send(Msg::Quit);
        });
    }
    // With `--run-seconds` the self-test is the short one around the settings dialog at the quit.
    let dialog_at_quit = config.run_seconds.is_some();
    let scenario = config.scenario;
    let selftest = config.selftest.then(|| {
        let (wake, log) = (wake.clone(), log.clone());
        let app_dir = config.app_dir.clone();
        std::thread::spawn(move || match scenario {
            Scenario::Start => selftest_start(wake, log, probes),
            Scenario::Operations => selftest_operations(wake, log, probes),
            Scenario::Menu => selftest_menu(wake, log, probes),
            Scenario::Unresponsive => selftest_unresponsive(wake, log),
            Scenario::CloseWhileBusy => selftest_while_busy(wake, log, WM_CLOSE, 0),
            Scenario::SessionEndWhileBusy => selftest_while_busy(wake, log, WM_ENDSESSION, 1),
            Scenario::Gui => gui_selftest::run(wake, log, app_dir, probes),
            Scenario::GuiAdmin => gui_selftest::run_admin(wake, log, app_dir, probes, false, false),
            Scenario::GuiAdminQuit => {
                gui_selftest::run_admin(wake, log, app_dir, probes, true, false)
            }
            Scenario::GuiAdminEnd => gui_selftest::run_admin_end(wake, log, probes),
            Scenario::GuiAdminChangeEnd => {
                gui_selftest::run_admin_change_end(wake, log, app_dir, probes, false)
            }
            Scenario::GuiAdminRevokeEnd => {
                gui_selftest::run_admin_change_end(wake, log, app_dir, probes, true)
            }
            Scenario::GuiAdminSaveConflict => {
                gui_selftest::run_admin_save_conflict(wake, log, app_dir, probes)
            }
            Scenario::GuiAdminConfirmEnd => {
                gui_selftest::run_admin_confirm_end(wake, log, app_dir, probes)
            }
            Scenario::GuiAdminGuards => gui_selftest::run_admin_guards(wake, log, app_dir, probes),
            Scenario::GuiDelete => gui_selftest::run_delete(wake, log, app_dir, probes, false),
            Scenario::GuiDeleteSessionEnd => {
                gui_selftest::run_delete(wake, log, app_dir, probes, true)
            }
            Scenario::GuiAdminUnknown => {
                gui_selftest::run_admin(wake, log, app_dir, probes, false, true)
            }
            Scenario::ControllerEnd => gui_selftest::controller_end(wake, log, probes, false),
            Scenario::ControllerPanic => gui_selftest::controller_end(wake, log, probes, true),
            Scenario::Edit => edit_selftest::run(wake, log, app_dir, probes, Variant::Full),
            Scenario::EditPickerQuit => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::PickerQuit)
            }
            Scenario::EditPickerSessionEnd => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::PickerSessionEnd)
            }
            Scenario::EditSavePanic => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::SavePanic)
            }
            Scenario::EditPickerStuck => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::PickerStuck)
            }
            Scenario::EditPickerStuckSessionEnd => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::PickerStuckSessionEnd)
            }
            Scenario::EditSaveUnknown => {
                edit_selftest::run(wake, log, app_dir, probes, Variant::SaveUnknown)
            }
            Scenario::Standard if dialog_at_quit => selftest_dialog_at_quit(wake, log, probes),
            Scenario::Standard => selftest(wake, log, app_dir, probes),
        })
    });

    // The message loop. It ends when the window is destroyed (`finish`). The settings dialog is
    // modeless and lives in this same loop: its keyboard (Tab, Enter, Esc) goes through
    // `IsDialogMessageW`, which handles the message itself when it is the dialog's.
    // SAFETY: a standard loop on the thread that owns the window, the tray icon and the dialog.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            let settings_dialog = dialog::current();
            // UI event diagnostics (when on): a left mouse button message, mnemonic or queued
            // BM_CLICK for the dialog is one input until the end of this turn (`diag`); the
            // message itself is handled exactly as without them.
            let input = if crate::diag::enabled() {
                crate::diag::input_begin(settings_dialog, &message)
            } else {
                None
            };
            if !settings_dialog.is_null()
                && (dialog::page_key(&message) || IsDialogMessageW(settings_dialog, &message) != 0)
            {
                if let Some(input) = &input {
                    input.dialog_took();
                }
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    // Every dialog window was destroyed with or before its owner (`finish_now`).
    append_log(
        &log,
        &format!(
            "dialog_windows made={} alive={} peak={} destroyed_during_picker={}",
            dialog::windows_made(),
            dialog::windows_alive(),
            dialog::windows_peak(),
            dialog::destroyed_during_picker()
        ),
    );
    // Whether the quit ended cleanly: every supervisor stopped and the operations thread finished.
    let clean = UI.with(
        |cell| match cell.borrow().as_ref().and_then(|ui| ui.quit_report) {
            Some(report) => report.is_clean(),
            None => true,
        },
    );
    UI.with(|cell| *cell.borrow_mut() = None);
    append_log(
        &log,
        if clean {
            "exit=done"
        } else {
            "exit=incomplete"
        },
    );
    let quit_code = if clean { 0 } else { EXIT_QUIT_INCOMPLETE };
    match selftest {
        Some(handle) => match handle.join() {
            Ok(true) => quit_code,
            _ => 6,
        },
        None => quit_code,
    }
}

/// Self-test only: ends a stand-in server of this tray the way a crash would.
fn terminate(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    // SAFETY: a process this tray started (its pid as its supervisor reported it); the handle is
    // closed.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let done = TerminateProcess(handle, 1) != 0;
        CloseHandle(handle);
        done
    }
}

/// The self-test with `--run-seconds` (Slice 2C-2): the settings dialog is shown when the run's own
/// timer quits the tray. A Quit clicked in the menu is refused while the dialog is shown; the quit
/// the tray asks for itself is carried out, and the dialog goes with it.
fn selftest_dialog_at_quit(wake: Wake, log: Option<PathBuf>, probes: Arc<Probes>) -> bool {
    let mut ok = true;
    let mut step = |name: &str, passed: bool| {
        append_log(
            &log,
            &format!(
                "selftest step={name} {}",
                if passed { "ok" } else { "FAIL" }
            ),
        );
        ok &= passed;
    };
    let wait_flag = |want: &dyn Fn() -> bool, seconds: u64| {
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until {
            if want() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    };
    let running = || {
        let all = probes.statuses.lock().unwrap().clone();
        !all.is_empty() && all.iter().all(|s| s.snapshot.state == ServerState::Running)
    };
    let dialog_open = || {
        probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN && !dialog::current().is_null()
    };
    step("servers_running", wait_flag(&running, 25));
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    step("dialog_open_before_quit", wait_flag(&dialog_open, 10));
    let refused_before = probes.refused.load(Ordering::SeqCst);
    wake.send(Msg::Act(Action::Quit));
    wake.send(Msg::Menu("quit".into()));
    std::thread::sleep(Duration::from_millis(500));
    step(
        "user_quit_refused_while_dialog_open",
        probes.refused.load(Ordering::SeqCst) == refused_before + 2
            && !probes.quitting.load(Ordering::SeqCst)
            && dialog_open(),
    );
    // Review round 1 (F-05): from now on every wake-up of the UI thread is lost, the quit thread's
    // too. The run's own quit, the servers' reports and the quit's report stay in the channel: only
    // the watch timer finds them, and the quit must still finish in order.
    fault::arm(Fault::WakeLost, fault::ALWAYS);
    step(
        "internal_quit_while_dialog_open",
        wait_flag(&|| probes.quitting.load(Ordering::SeqCst), 30),
    );
    // The fault really happened: the quit itself came without its wake-up (R2-F4).
    step("wake_ups_were_lost", fault::taken(Fault::WakeLost) > 0);
    ok
}

/// Posts a message to the settings dialog's window now, as a click or a key would (self-test).
fn post_to_dialog(msg: u32, wparam: WPARAM) -> bool {
    let shown = dialog::current();
    // SAFETY: a message posted to the dialog's own window (none: refused by Windows); nothing waits.
    !shown.is_null() && unsafe { PostMessageW(shown, msg, wparam, 0) } != 0
}

/// Waits until `want` holds, at most `seconds` (self-test).
fn wait_until(want: &dyn Fn() -> bool, seconds: u64) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until {
        if want() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

/// The step logger of the scenario self-tests.
fn stepper(log: Option<PathBuf>) -> impl FnMut(&str, bool) -> bool {
    move |name: &str, passed: bool| {
        append_log(
            &log,
            &format!(
                "selftest step={name} {}",
                if passed { "ok" } else { "FAIL" }
            ),
        );
        passed
    }
}

/// `--selftest-scenario start` (review round 1, F-01 and F-03): the operations thread's start (the
/// first run, the first reading) is held, then panics. The dialog asked for meanwhile waits for it
/// (every user operation refused while it is asked for), and is made once the thread ended, with
/// no other message: the watch timer cannot be set in this run, so only the thread's own end
/// notice can bring it. The start is held by a latch the self-test releases (R2-F4), not a sleep.
fn selftest_start(wake: Wake, log: Option<PathBuf>, probes: Arc<Probes>) -> bool {
    let mut step = stepper(log);
    let mut ok = true;
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || phase() == DIALOG_OPEN && !dialog::current().is_null();
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let waiting = wait_until(
        &|| {
            phase() == DIALOG_REQUESTED
                && probes.dialog_wait.load(Ordering::SeqCst) == WAIT_OPERATIONS
        },
        10,
    );
    ok &= step(
        "dialog_waits_for_the_start",
        waiting
            && dialog::current().is_null()
            && dialog::windows_made() == 0
            && fault::taken(Fault::StartPanic) == 0,
    );
    // Requested: every user operation is refused, Quit included (R2-F4).
    let refused_before = probes.refused.load(Ordering::SeqCst);
    let blocked = [
        Msg::Act(Action::StopAll),
        Msg::Act(Action::StartAll),
        Msg::Act(Action::Reload),
        Msg::Act(Action::ToggleAutostart),
        Msg::Act(Action::Quit),
        Msg::Menu("quit".into()),
    ];
    let count = blocked.len() as u64;
    for msg in blocked {
        wake.send(msg);
    }
    ok &= step(
        "operations_refused_while_the_dialog_is_asked_for",
        wait_until(
            &|| probes.refused.load(Ordering::SeqCst) == refused_before + count,
            10,
        ) && phase() == DIALOG_REQUESTED
            && !probes.quitting.load(Ordering::SeqCst),
    );
    fault::release(Fault::StartSlow);
    ok &= step(
        "dialog_opens_once_the_start_ended_without_another_message",
        wait_until(&dialog_open, 20) && fault::taken(Fault::StartPanic) == 1,
    );
    // Slice 2C-3: what changed while it was only asked for (the operations thread ended) is what
    // it shows when it is made.
    let ended = t(Lang::detect(), Key::DialogControllerEnded);
    ok &= step(
        "dialog_shows_what_changed_while_it_was_asked_for",
        wait_until(
            &|| gui_selftest::text_of(dialog::control(dialog::ids::STATUS)).starts_with(&ended),
            10,
        ),
    );
    ok &= step(
        "dialog_closes",
        post_to_dialog(WM_COMMAND, dialog::IDCANCEL)
            && wait_until(
                &|| phase() == DIALOG_CLOSED && dialog::current().is_null(),
                10,
            ),
    );
    wake.send(Msg::Quit);
    ok
}

/// `--selftest-scenario operations` (review round 1, F-01 and F-05): an operation's thread panics
/// while the dialog waits for it (the operation held by a latch until the dialog is seen waiting);
/// the dialog is made once the thread ended, with no other message (no watch timer in this run).
/// Then the quit's report and the next nudges lose their wake-ups, still with no watch timer: a
/// later nudge of the quit thread brings it (R2-F2: a finite run of failures is recovered from).
fn selftest_operations(wake: Wake, log: Option<PathBuf>, probes: Arc<Probes>) -> bool {
    let mut step = stepper(log);
    let mut ok = true;
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || phase() == DIALOG_OPEN && !dialog::current().is_null();
    ok &= step(
        "operations_thread_started",
        wait_until(&|| probes.controller.lock().unwrap().is_some(), 15),
    );
    fault::arm(Fault::OperationPanic, 1);
    fault::hold(Fault::OperationPanic);
    wake.send(Msg::Act(Action::Reload));
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    ok &= step(
        "dialog_waits_for_the_operation",
        wait_until(
            &|| {
                phase() == DIALOG_REQUESTED
                    && probes.dialog_wait.load(Ordering::SeqCst) == WAIT_OPERATIONS
            },
            10,
        ) && dialog::current().is_null(),
    );
    fault::release(Fault::OperationPanic);
    ok &= step(
        "dialog_opens_once_the_operations_thread_ended_without_another_message",
        wait_until(&dialog_open, 20) && fault::taken(Fault::OperationPanic) == 1,
    );
    // Slice 2C-3: the dialog says the settings are not read any more (the last reading is shown,
    // never as the current file).
    let ended = t(Lang::detect(), Key::DialogControllerEnded);
    ok &= step(
        "dialog_says_the_settings_are_not_read_any_more",
        wait_until(
            &|| gui_selftest::text_of(dialog::control(dialog::ids::STATUS)).starts_with(&ended),
            10,
        ),
    );
    ok &= step(
        "dialog_closes",
        post_to_dialog(WM_COMMAND, dialog::IDCANCEL)
            && wait_until(
                &|| phase() == DIALOG_CLOSED && dialog::current().is_null(),
                10,
            ),
    );
    fault::arm(Fault::QuitDoneWakeLost, 1);
    wake.send(Msg::Quit);
    ok
}

/// `--selftest-scenario menu` (review round 2, R2-F1): the notices of a menu loop's end are lost
/// or cannot be posted. The menu is opened exactly as a click on the icon opens it; the faults
/// hit the product's own hops. Each time the end is settled by its watch (never while a loop
/// runs, never by an earlier loop's notice), the dialog that waited for it is made, and when
/// nothing can confirm the end the request is dropped instead of waiting for ever. Last, the quit
/// comes with a menu open whose notice is lost: it finishes in order, not by its deadline.
fn selftest_menu(wake: Wake, log: Option<PathBuf>, probes: Arc<Probes>) -> bool {
    let mut step = stepper(log.clone());
    let mut ok = true;
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || phase() == DIALOG_OPEN && !dialog::current().is_null();
    let waiting_for_menu =
        || phase() == DIALOG_REQUESTED && probes.dialog_wait.load(Ordering::SeqCst) == WAIT_MENU;
    let settled = || menu_stage() == MenuStage::Closed;
    let revision = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.revision)
    };
    // A menu can be closed by the desktop before anything is done with it: tried again.
    let open_menu = || {
        for attempt in 1..=3 {
            if !wait_until(&settled, 5) {
                return false;
            }
            wake.send(Msg::OpenMenuProbe);
            if wait_until(&menu_open, 5) {
                return true;
            }
            append_log(&log, &format!("selftest menu_attempt={attempt} not_opened"));
        }
        false
    };
    let close_menu = || {
        wake.send(Msg::CloseMenuProbe);
        wait_until(&|| !menu_open(), 5)
    };
    let close_dialog = || {
        post_to_dialog(WM_COMMAND, dialog::IDCANCEL)
            && wait_until(
                &|| phase() == DIALOG_CLOSED && dialog::current().is_null(),
                10,
            )
    };
    ok &= step(
        "operations_thread_started",
        wait_until(&|| probes.controller.lock().unwrap().is_some(), 15),
    );
    // The first hop lost, the second lost, the second not posted: the dialog asked for while the
    // menu was open is made once the watch settled the loop's end.
    for (name, fault) in [
        (
            "dialog_is_made_although_the_first_notice_was_lost",
            Fault::MenuHop0Lost,
        ),
        (
            "dialog_is_made_although_the_second_notice_was_lost",
            Fault::MenuHop1Lost,
        ),
        (
            "dialog_is_made_although_the_second_notice_was_not_posted",
            Fault::MenuHop1Fail,
        ),
    ] {
        let recoveries = MENU_RECOVERIES.load(Ordering::SeqCst);
        let opened = open_menu();
        fault::arm(fault, 1);
        wake.send(Msg::Act(Action::OpenSettingsDialog));
        let waited = wait_until(&waiting_for_menu, 5);
        let closed = close_menu();
        let shown = wait_until(&dialog_open, 10);
        ok &= step(
            name,
            opened
                && waited
                && closed
                && shown
                && fault::taken(fault) == 1
                && MENU_RECOVERIES.load(Ordering::SeqCst) > recoveries
                && settled(),
        );
        ok &= close_dialog();
    }
    // The first notice cannot be posted and no watch can be set (neither the menu's nor the
    // dialog's): nothing can confirm the end, so the request is dropped and operations are
    // accepted again. The menu is not settled by guess: the next loop's end settles it.
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    let opened = open_menu();
    fault::arm(Fault::MenuWatchTimerFail, 1);
    fault::arm(Fault::MenuHop0Fail, 1);
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let waited = wait_until(&waiting_for_menu, 5);
    let closed = close_menu();
    let dropped = wait_until(&|| phase() == DIALOG_CLOSED, 10);
    let still_closing = menu_stage() == MenuStage::Closing;
    let (refused, before) = (probes.refused.load(Ordering::SeqCst), revision());
    wake.send(Msg::Act(Action::Reload));
    let accepted =
        wait_until(&|| revision() > before, 10) && probes.refused.load(Ordering::SeqCst) == refused;
    fault::clear(Fault::WatchTimerFail);
    ok &= step(
        "dialog_request_is_dropped_when_nothing_can_confirm_the_menu_end",
        opened
            && waited
            && closed
            && dropped
            && dialog::current().is_null()
            && still_closing
            && accepted,
    );
    let reopened = open_menu_from_closing(&wake, &log);
    ok &= step(
        "the_menu_settles_with_the_next_loop_end",
        reopened && close_menu() && wait_until(&settled, 5),
    );
    // Lost and not watched: the menu stays closing. It is opened again before anything settled
    // it, the dialog's watch ticks meanwhile: a loop that runs is never settled. Its own end then
    // settles it, and the dialog asked for meanwhile is made.
    let opened = open_menu();
    fault::arm(Fault::MenuHop0Lost, 1);
    fault::arm(Fault::MenuWatchTimerFail, 1);
    let closed = close_menu();
    let stuck = menu_stage() == MenuStage::Closing;
    let reopened = open_menu_from_closing(&wake, &log);
    let recoveries = MENU_RECOVERIES.load(Ordering::SeqCst);
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let waited = wait_until(&waiting_for_menu, 5);
    // The watch ticks every 500 ms: three of them while the menu runs.
    std::thread::sleep(Duration::from_millis(1600));
    let held = menu_open()
        && MENU_RECOVERIES.load(Ordering::SeqCst) == recoveries
        && phase() == DIALOG_REQUESTED;
    let closed_again = close_menu();
    let shown = wait_until(&dialog_open, 10);
    ok &= step(
        "a_menu_opened_again_is_never_settled_by_the_watch",
        opened && closed && stuck && reopened && waited && held && closed_again && shown,
    );
    ok &= close_dialog() && wait_until(&settled, 5);
    // Lost and not watched again: an earlier loop's notice arriving late settles nothing; the
    // latest loop's own notice, kept while the UI was borrowed and then not posted, is made up for
    // by the watch set again for it.
    let opened = open_menu();
    fault::arm(Fault::MenuHop0Lost, 1);
    fault::arm(Fault::MenuWatchTimerFail, 1);
    let closed = close_menu();
    let exit = MENU_LOOPS_EXITED.load(Ordering::SeqCst);
    let owner = probes.window.load(Ordering::SeqCst) as HWND;
    // SAFETY: a message posted to the tray's own hidden window; nothing waits.
    unsafe { PostMessageW(owner, WM_MENU_CLOSED, 1, (exit - 1) as LPARAM) };
    std::thread::sleep(Duration::from_millis(700));
    ok &= step(
        "an_earlier_loops_notice_settles_nothing",
        opened && closed && menu_stage() == MenuStage::Closing,
    );
    fault::arm(Fault::DeferredPostFail, 1);
    wake.send(Msg::SendWhileBusy(WM_MENU_CLOSED, 1, exit as LPARAM));
    ok &= step(
        "a_kept_notice_that_cannot_be_posted_is_made_up_for_by_the_watch",
        wait_until(&settled, 10) && fault::taken(Fault::DeferredPostFail) == 1,
    );
    // The quit, with a menu open whose end's first notice is lost.
    let opened = open_menu();
    fault::arm(Fault::MenuHop0Lost, 1);
    ok &= step("quit_with_the_menu_open", opened);
    wake.send(Msg::Quit);
    ok
}

/// Opens the menu while the stage may still be `Closing` (a loop's end not settled): a new loop
/// may begin whatever the stage (self-test of R2-F1).
fn open_menu_from_closing(wake: &Wake, log: &Option<PathBuf>) -> bool {
    for attempt in 1..=3 {
        wake.send(Msg::OpenMenuProbe);
        if wait_until(&menu_open, 5) {
            return true;
        }
        append_log(log, &format!("selftest menu_attempt={attempt} not_opened"));
    }
    false
}

/// `--selftest-scenario unresponsive` (review round 2, R2-F2): the quit's report and every wake-up
/// after it are lost and the watch timer cannot be set: the UI never takes the report. The quit
/// thread ends the process after its bound, as an incomplete quit (exit 7), destroying nothing.
fn selftest_unresponsive(wake: Wake, log: Option<PathBuf>) -> bool {
    let mut step = stepper(log);
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    fault::arm(Fault::QuitDoneWakesAllLost, 1);
    wake.send(Msg::Quit);
    step("quit_asked", true)
}

/// `--selftest-scenario close-while-busy` / `session-end-while-busy` (review round 2, R2-F3):
/// `message` reaches the window while the UI is borrowed. It is kept, an operation handled after
/// it in the same handler is refused, and the quit is carried out as soon as the borrow ends. For
/// the session's end, one that is called off (`wparam` 0) comes first and changes nothing.
fn selftest_while_busy(wake: Wake, log: Option<PathBuf>, message: u32, wparam: WPARAM) -> bool {
    let mut step = stepper(log);
    if message == WM_ENDSESSION {
        wake.send(Msg::SendWhileBusy(WM_ENDSESSION, 0, 0));
    }
    wake.send(Msg::SendWhileBusy(message, wparam, 0));
    step("sent_while_busy", true)
}

/// `--selftest-scenario gui` (Slice 2C-3).
mod edit_selftest;
mod gui_selftest;
use edit_selftest::Variant;

/// Outcomes of the self-test's icon-loss injection.
const ICON_LOSS_NONE: u8 = 0;
const ICON_LOSS_DONE: u8 = 1;
const ICON_LOSS_FAILED: u8 = 2;

/// A scripted run through the same paths a person uses: every action is the one a menu click sends,
/// every wait is for the state the supervisors report. Each step is logged as `selftest step=...`.
/// It expects a settings file with at least two instances that start automatically (the first two
/// are "A" and "B" below), served by a stand-in server.
fn selftest(wake: Wake, log: Option<PathBuf>, app_dir: PathBuf, probes: Arc<Probes>) -> bool {
    let mut ok = true;
    let mut step = |name: &str, passed: bool| {
        append_log(
            &log,
            &format!(
                "selftest step={name} {}",
                if passed { "ok" } else { "FAIL" }
            ),
        );
        ok &= passed;
        passed
    };
    let statuses = || probes.statuses.lock().unwrap().clone();
    let wait_for = |seconds: u64, condition: &dyn Fn(&[Status]) -> bool| {
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until {
            if condition(&statuses()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };
    let wait = |condition: &dyn Fn(&[Status]) -> bool| wait_for(25, condition);
    let wait_controller = |condition: &dyn Fn(&ControllerState) -> bool| {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if probes
                .controller
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(condition)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };
    let of = |all: &[Status], id: &str| all.iter().find(|s| s.id == id).cloned();
    let state = |all: &[Status], id: &str| of(all, id).map(|s| s.snapshot.state);
    let pid = |id: &str| of(&statuses(), id).and_then(|s| s.snapshot.pid);
    let Ok(on_disk) = settings::load(&app_dir) else {
        step("settings_readable", false);
        wake.send(Msg::Quit);
        return false;
    };
    if on_disk.instances.len() < 2 {
        step("two_instances_configured", false);
        wake.send(Msg::Quit);
        return false;
    }
    let (a, b) = (
        on_disk.instances[0].id.clone(),
        on_disk.instances[1].id.clone(),
    );
    let (a, b) = (a.as_str(), b.as_str());
    let running = |all: &[Status], id: &str| state(all, id) == Some(ServerState::Running);
    let stopped = |all: &[Status], id: &str| state(all, id) == Some(ServerState::Stopped);
    if !step(
        "both_running_after_start",
        wait(&|all| running(all, a) && running(all, b)),
    ) {
        wake.send(Msg::Quit);
        return false;
    }
    wake.send(Msg::Probe);
    // One instance is stopped, started and restarted; the other is not touched.
    let b_pid = pid(b);
    wake.send(Msg::InstanceAct(a.into(), InstanceOp::Stop));
    step(
        "stop_one_leaves_the_other",
        wait(&|all| stopped(all, a) && running(all, b)) && pid(b) == b_pid,
    );
    // A manual stop is final: nothing restarts the server on its own.
    std::thread::sleep(Duration::from_millis(1500));
    step(
        "stays_stopped_after_manual_stop",
        stopped(&statuses(), a) && pid(a).is_none(),
    );
    wake.send(Msg::InstanceAct(a.into(), InstanceOp::Start));
    step("start_one", wait(&|all| running(all, a)));
    let before_restart = pid(a);
    wake.send(Msg::InstanceAct(a.into(), InstanceOp::Restart));
    let restarted =
        wait(&|all| running(all, a) && of(all, a).and_then(|s| s.snapshot.pid) != before_restart);
    step(
        "restart_one_new_process",
        restarted && before_restart.is_some() && pid(b) == b_pid,
    );
    // A setting only read at a server's start is edited and reloaded: its instance says so. After
    // a restart that used it, the notice is gone (the server runs with what the file says).
    let free_port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .ok();
    let mut edited = on_disk.clone();
    if let Some(port) = free_port {
        edited.instances[0].listen_port = port;
    }
    let saved = free_port.is_some() && settings::save(&app_dir, &edited).is_ok();
    wake.send(Msg::Act(Action::Reload));
    step(
        "restart_notice_after_edit",
        saved && wait(&|all| of(all, a).is_some_and(|s| s.restart_needed)),
    );
    let before_edit_restart = pid(a);
    wake.send(Msg::InstanceAct(a.into(), InstanceOp::Restart));
    step(
        "restart_applies_edit_and_clears_notice",
        wait(&|all| {
            of(all, a).is_some_and(|s| {
                s.snapshot.state == ServerState::Running
                    && s.snapshot.pid != before_edit_restart
                    && !s.restart_needed
                    && s.snapshot.port == free_port
            })
        }),
    );
    // B's target is edited: B's server is stopped and B cannot be started; A runs on.
    let mut moved = edited.clone();
    moved.instances[1].vault_path = format!("{}.moved", moved.instances[1].vault_path);
    let saved = settings::save(&app_dir, &moved).is_ok();
    wake.send(Msg::Act(Action::Reload));
    step(
        "target_change_holds_and_stops",
        saved
            && wait(&|all| {
                stopped(all, b) && of(all, b).is_some_and(|s| s.hold.is_some()) && running(all, a)
            }),
    );
    wake.send(Msg::InstanceAct(b.into(), InstanceOp::Start));
    wake.send(Msg::InstanceAct(b.into(), InstanceOp::Restart));
    std::thread::sleep(Duration::from_millis(1500));
    step(
        "held_instance_does_not_start",
        stopped(&statuses(), b) && pid(b).is_none(),
    );
    // Stop All, then Start All: the held instance stays stopped.
    wake.send(Msg::Act(Action::StopAll));
    step("stop_all", wait(&|all| stopped(all, a) && stopped(all, b)));
    wake.send(Msg::Act(Action::StartAll));
    let started_all = wait(&|all| running(all, a));
    std::thread::sleep(Duration::from_millis(1000));
    step(
        "start_all_skips_the_held_instance",
        started_all && stopped(&statuses(), b) && pid(b).is_none(),
    );
    // The logon toggle, and the registry behind it (an isolated one in tests).
    let before = probes.controller.lock().unwrap().clone();
    wake.send(Msg::Act(Action::ToggleAutostart));
    step(
        "toggle_autostart",
        wait_controller(&|c| {
            before
                .as_ref()
                .is_some_and(|b| c.autostart_setting != b.autostart_setting)
        }),
    );
    wake.send(Msg::Act(Action::ToggleAutostart));
    step(
        "toggle_autostart_back",
        wait_controller(&|c| {
            before
                .as_ref()
                .is_some_and(|b| c.autostart_setting == b.autostart_setting)
        }),
    );
    // The menu's lifetime (F-08): the menu is opened exactly as a click on the icon opens it (its
    // modal loop owned by the icon's window). While it is open, the instances change (A is
    // renamed, with an ampersand): the rebuild waits for the menu to close and is done then.
    let wait_flag = |want: &dyn Fn() -> bool, seconds: u64| {
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until {
            if want() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    };
    // A menu can also be closed by the desktop (another window taking the foreground): such an
    // attempt shows nothing and is made again, up to three times; each is logged.
    let mut menu_steps = None;
    for attempt in 1..=3 {
        let build_before = probes.build.load(Ordering::SeqCst);
        let deferred_before = probes.deferred.load(Ordering::SeqCst);
        let exits_before = MENU_LOOPS_EXITED.load(Ordering::SeqCst);
        wake.send(Msg::OpenMenuProbe);
        if !wait_flag(&menu_open, 5) {
            append_log(&log, &format!("selftest menu_attempt={attempt} not_opened"));
            continue;
        }
        let mut renamed = moved.clone();
        renamed.instances[0].name = format!("{} R&D {attempt}", renamed.instances[0].name);
        let saved = settings::save(&app_dir, &renamed).is_ok();
        wake.send(Msg::Act(Action::Reload));
        let deferred = wait_flag(
            &|| {
                probes.deferred.load(Ordering::SeqCst) > deferred_before
                    || MENU_LOOPS_EXITED.load(Ordering::SeqCst) > exits_before
            },
            10,
        );
        // Closed by the desktop before the reload reached the tray: nothing was shown.
        let closed_early = MENU_LOOPS_EXITED.load(Ordering::SeqCst) > exits_before
            && probes.deferred.load(Ordering::SeqCst) == deferred_before;
        let held_back = saved
            && deferred
            && !closed_early
            && menu_open()
            && probes.build.load(Ordering::SeqCst) == build_before;
        wake.send(Msg::CloseMenuProbe);
        let rebuilt_after = wait_flag(
            &|| !menu_open() && probes.build.load(Ordering::SeqCst) > build_before,
            10,
        );
        append_log(
            &log,
            &format!(
                "selftest menu_attempt={attempt} saved={saved} closed_early={closed_early} held_back={held_back} rebuilt_after={rebuilt_after}"
            ),
        );
        if closed_early {
            continue;
        }
        menu_steps = Some((held_back, rebuilt_after));
        break;
    }
    step("menu_loop_seen_by_the_tray", menu_steps.is_some());
    let (held_back, rebuilt_after) = menu_steps.unwrap_or((false, false));
    step("rebuild_deferred_while_the_menu_is_open", held_back);
    step("rebuild_done_once_the_menu_closed", rebuilt_after);
    // Slice 2C-2: the settings dialog. Shown once however often it is asked for; while it is shown
    // every user operation is refused when it arrives (a click of the menu now shown included);
    // the servers go on being watched and restarted; OK, Cancel, Esc and WM_CLOSE close it, and
    // opening and closing it changes no file.
    let file_before = std::fs::read(settings::path(&app_dir)).ok();
    let made_before = dialog::windows_made();
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || phase() == DIALOG_OPEN && !dialog::current().is_null();
    let dialog_gone =
        || phase() == DIALOG_CLOSED && dialog::current().is_null() && dialog::windows_alive() == 0;
    let open_dialog = || {
        wake.send(Msg::Act(Action::OpenSettingsDialog));
        wait_flag(&dialog_open, 10)
    };
    let revision = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.revision)
    };
    step("dialog_opens", open_dialog());
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    wake.send(Msg::Menu("settings_dialog".into()));
    std::thread::sleep(Duration::from_millis(500));
    step(
        "dialog_not_doubled",
        dialog_open() && dialog::windows_made() == made_before + 1 && dialog::windows_alive() == 1,
    );
    let refused_before = probes.refused.load(Ordering::SeqCst);
    let (a_pid, revision_before) = (pid(a), revision());
    let build = probes.build.load(Ordering::SeqCst);
    let blocked = [
        Msg::Menu(instance_item_id(build, InstanceOp::Stop, a)),
        Msg::InstanceAct(a.into(), InstanceOp::Restart),
        Msg::InstanceAct(a.into(), InstanceOp::CopyId),
        Msg::Act(Action::StopAll),
        Msg::Act(Action::Reload),
        Msg::Act(Action::ToggleAutostart),
        Msg::Menu("quit".into()),
    ];
    let count = blocked.len() as u64;
    for msg in blocked {
        wake.send(msg);
    }
    std::thread::sleep(Duration::from_millis(1500));
    step(
        "operations_refused_while_dialog_open",
        probes.refused.load(Ordering::SeqCst) == refused_before + count
            && running(&statuses(), a)
            && pid(a) == a_pid
            && revision() == revision_before
            && !probes.quitting.load(Ordering::SeqCst)
            && dialog_open(),
    );
    // A server that crashes while the dialog is shown is seen and restarted as ever.
    let crashed = a_pid.is_some_and(terminate);
    step(
        "crash_restarts_while_dialog_open",
        crashed
            && wait(&|all| running(all, a) && of(all, a).and_then(|s| s.snapshot.pid) != a_pid)
            && dialog_open(),
    );
    let close = |how: &str| {
        let shown = dialog::current();
        // SAFETY: messages posted to the dialog's own window (or one of its controls), as a click,
        // a key or the window's close button would; nothing waits. A control that is not there is
        // a failure here, never a message to no window.
        let posted = unsafe {
            match how {
                // Close clicked: BN_CLICKED from the button itself.
                "close_button" => PostMessageW(
                    shown,
                    WM_COMMAND,
                    dialog::IDCANCEL,
                    dialog::control(dialog::ids::CLOSE) as LPARAM,
                ),
                "cancel" => PostMessageW(shown, WM_COMMAND, dialog::IDCANCEL, 0),
                // The key goes to the focused list; `IsDialogMessageW` makes it IDCANCEL.
                "escape" => {
                    let list = dialog::control(dialog::ids::LIST);
                    if list.is_null() {
                        0
                    } else {
                        PostMessageW(list, WM_KEYDOWN, 0x1B /* VK_ESCAPE */, 0)
                    }
                }
                _ => PostMessageW(shown, WM_CLOSE, 0, 0),
            }
        } != 0;
        posted && wait_flag(&dialog_gone, 10)
    };
    // Slice 2C-3: Enter (the key, and the IDOK it becomes) closes nothing and applies nothing.
    let list = dialog::control(dialog::ids::LIST);
    // SAFETY: messages posted to the dialog's own list and window; nothing waits.
    let entered = !list.is_null()
        && unsafe {
            PostMessageW(list, WM_KEYDOWN, 0x0D /* VK_RETURN */, 0)
        } != 0
        && post_to_dialog(WM_COMMAND, dialog::IDOK);
    std::thread::sleep(Duration::from_millis(700));
    step(
        "dialog_enter_does_not_close",
        entered && dialog_open() && dialog::windows_alive() == 1,
    );
    step("dialog_closes_with_close_button", close("close_button"));
    let before_reload = revision();
    wake.send(Msg::Act(Action::Reload));
    step(
        "operations_accepted_after_dialog_closed",
        wait_controller(&|c| Some(c.revision) > before_reload),
    );
    for how in ["cancel", "escape", "wm_close"] {
        let closed = open_dialog() && close(how);
        step(&format!("dialog_closes_with_{how}"), closed);
    }
    step(
        "dialog_changes_no_file",
        file_before.is_some() && std::fs::read(settings::path(&app_dir)).ok() == file_before,
    );
    step(
        "one_dialog_window_each_time_none_left",
        dialog::windows_made() == made_before + 4 && dialog::windows_alive() == 0,
    );
    // Review round 1: the dialog's messages and reports are refused or lost, its window cannot be
    // made or destroyed. Each time the tray finds what is real by itself (the self-test sends no
    // other message), refuses operations while a window of the dialog exists, and accepts the first
    // one as soon as none does.
    let made_before_faults = dialog::windows_made();
    let accepted_now = || {
        let (refused, before) = (probes.refused.load(Ordering::SeqCst), revision());
        wake.send(Msg::Act(Action::Reload));
        wait_controller(&|c| Some(c.revision) > before)
            && probes.refused.load(Ordering::SeqCst) == refused
    };
    fault::arm(Fault::CreatePostFail, 1);
    step(
        "dialog_creation_post_failure_is_scheduled_again",
        open_dialog() && fault::taken(Fault::CreatePostFail) == 1 && close("close_button"),
    );
    fault::arm(Fault::CreatePostLost, 1);
    step(
        "dialog_creation_lost_on_its_way_is_scheduled_again",
        open_dialog() && fault::taken(Fault::CreatePostLost) == 1 && close("close_button"),
    );
    fault::arm(Fault::CreatedEventLost, 1);
    step(
        "dialog_made_without_its_report_is_seen_open",
        open_dialog() && fault::taken(Fault::CreatedEventLost) == 1 && close("close_button"),
    );
    fault::arm(Fault::CreateWindowFail, 1);
    fault::arm(Fault::CreateFailedEventLost, 1);
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let failed_unreported = wait_flag(
        &|| fault::taken(Fault::CreateFailedEventLost) == 1 && phase() == DIALOG_CLOSED,
        10,
    );
    step(
        "dialog_failed_without_its_report_is_closed_and_operations_accepted",
        failed_unreported && dialog::current().is_null() && accepted_now(),
    );
    // The destruction's post is refused and its report is lost, and there is no watch timer: it is
    // destroyed at once and seen gone at once, with no other message.
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    let shown = open_dialog();
    fault::arm(Fault::DestroyPostFail, 1);
    fault::arm(Fault::DestroyedEventLost, 1);
    let closed = shown && close("close_button");
    fault::clear(Fault::WatchTimerFail);
    step(
        "dialog_destruction_post_failure_closes_at_once",
        closed
            && fault::taken(Fault::DestroyPostFail) == 1
            && fault::taken(Fault::DestroyedEventLost) == 1
            && accepted_now(),
    );
    // The destruction is lost on its way and its report too: the watch timer destroys it again
    // and sees it gone.
    let shown = open_dialog();
    fault::arm(Fault::DestroyPostLost, 1);
    fault::arm(Fault::DestroyedEventLost, 1);
    step(
        "dialog_destruction_and_its_report_lost_still_close",
        shown
            && close("close_button")
            && fault::taken(Fault::DestroyPostLost) == 1
            && fault::taken(Fault::DestroyedEventLost) == 2
            && accepted_now(),
    );
    // The window goes and its report is lost, and there is no watch timer: the very first
    // operation after it is accepted (it is looked at before the operation is decided).
    fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    let shown = open_dialog();
    fault::arm(Fault::DestroyedEventLost, 1);
    let gone = shown
        && post_to_dialog(WM_COMMAND, dialog::IDCANCEL)
        && wait_flag(&|| dialog::current().is_null(), 10);
    let first_accepted = gone && accepted_now();
    fault::clear(Fault::WatchTimerFail);
    step(
        "first_operation_after_an_unreported_end_is_accepted",
        first_accepted && fault::taken(Fault::DestroyedEventLost) == 3 && dialog_gone(),
    );
    // DestroyWindow fails: destroyed again, then shown open again; operations stay refused all
    // along, and it closes normally once it can be destroyed.
    let shown = open_dialog();
    let fails = 1 + u32::from(crate::uiflow::DESTROY_RETRIES);
    fault::arm(Fault::DestroyWindowFail, fails);
    let back_open = shown
        && post_to_dialog(WM_COMMAND, dialog::IDCANCEL)
        && wait_flag(
            &|| fault::taken(Fault::DestroyWindowFail) == fails && phase() == DIALOG_OPEN,
            10,
        )
        && dialog_open();
    let (refused_before, revision_before) = (probes.refused.load(Ordering::SeqCst), revision());
    wake.send(Msg::Act(Action::Reload));
    std::thread::sleep(Duration::from_millis(700));
    step(
        "dialog_that_cannot_be_destroyed_keeps_operations_refused_and_is_shown_open_again",
        back_open
            && probes.refused.load(Ordering::SeqCst) == refused_before + 1
            && revision() == revision_before
            && dialog_open()
            && close("close_button"),
    );
    // Reports of an earlier dialog, and other notifications of the buttons, change nothing.
    let shown = open_dialog();
    let current = dialog::current_generation().unwrap_or(0);
    let owner = probes.window.load(Ordering::SeqCst) as HWND;
    for event in [
        EVENT_DESTROYED,
        EVENT_CLOSE,
        EVENT_CREATED,
        EVENT_CREATE_FAILED,
    ] {
        // SAFETY: a message posted to the tray's own hidden window; nothing waits.
        unsafe { PostMessageW(owner, WM_DIALOG_EVENT, (current - 1) as WPARAM, event) };
    }
    std::thread::sleep(Duration::from_millis(700));
    step(
        "reports_of_an_earlier_dialog_change_nothing",
        shown && dialog_open() && dialog::current_generation() == Some(current),
    );
    for code in [1usize, 5, 6, 7] {
        post_to_dialog(WM_COMMAND, dialog::IDOK | (code << 16));
        post_to_dialog(WM_COMMAND, dialog::IDCANCEL | (code << 16));
    }
    std::thread::sleep(Duration::from_millis(700));
    step(
        "other_button_notifications_do_not_close",
        dialog_open() && dialog::current_generation() == Some(current) && close("close_button"),
    );
    step(
        "one_window_at_most_none_left_after_the_faults",
        dialog::windows_made() == made_before_faults + 8
            && dialog::windows_alive() == 0
            && dialog::windows_peak() == 1,
    );
    // The shell loses the icon behind the tray's back (NIM_DELETE): the next updates are refused
    // and must not count as drawn. When the shell then announces a new taskbar, the latest state
    // is drawn again.
    let wait_render = |want: bool, seconds: u64| {
        let until = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < until {
            if probes.render_ok.load(Ordering::SeqCst) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    };
    probes.icon_loss.store(ICON_LOSS_NONE, Ordering::SeqCst);
    wake.send(Msg::InjectIconLoss);
    let injected = {
        let until = Instant::now() + Duration::from_secs(5);
        while probes.icon_loss.load(Ordering::SeqCst) == ICON_LOSS_NONE && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(25));
        }
        probes.icon_loss.load(Ordering::SeqCst) == ICON_LOSS_DONE
    };
    // A failed injection is a FAIL of its own, never a pass: without the fault the two steps below
    // would check nothing (or time out on a renderer that never had anything to retry).
    step("icon_loss_injected", injected);
    if injected {
        std::thread::sleep(Duration::from_millis(300));
        wake.send(Msg::Act(Action::StopAll));
        step(
            "refused_update_is_not_counted_as_drawn",
            wait_render(false, 10),
        );
        // The retries are bounded: they run out and the tray waits (the log shows the draws).
        step(
            "retries_are_bounded_then_wait",
            wait_render(false, 1) && {
                let until = Instant::now() + Duration::from_secs(15);
                while !probes.render_gave_up.load(Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(25));
                }
                probes.render_gave_up.load(Ordering::SeqCst)
            },
        );
    } else {
        append_log(
            &log,
            "selftest step=refused_update_is_not_counted_as_drawn NOT_RUN icon_loss_not_injected",
        );
        append_log(
            &log,
            "selftest step=retries_are_bounded_then_wait NOT_RUN icon_loss_not_injected",
        );
        wake.send(Msg::Act(Action::StopAll));
    }
    wake.send(Msg::SimulateTaskbarCreated);
    step(
        "latest_state_is_drawn_after_taskbar_created",
        wait(&|all| stopped(all, a) && stopped(all, b)) && wait_render(true, 15),
    );
    wake.send(Msg::ProbeRect);
    // A running instance at the quit: started again, then Quit stops it with the others.
    wake.send(Msg::InstanceAct(a.into(), InstanceOp::Start));
    step("running_before_quit", wait(&|all| running(all, a)));
    // A write accepted just before Quit must run to its end before the quit completes: the toggle
    // is sent and Quit follows at once. The file must then hold the flipped value.
    let expected = probes
        .controller
        .lock()
        .unwrap()
        .as_ref()
        .map(|c| !c.autostart_setting);
    append_log(
        &log,
        &format!("selftest quit_with_write_in_flight expect_autostart={expected:?}"),
    );
    wake.send(Msg::Act(Action::ToggleAutostart));
    wake.send(Msg::Quit);
    ok
}

#[cfg(test)]
mod admin_record_tests {
    use super::*;

    fn report(id: u64, instance: &str, outcome: AdminOutcome) -> AdminReport {
        AdminReport {
            request: crate::admin::AdminRequest {
                id,
                origin: 1,
                op: AdminOp::Approve,
                instance_id: instance.to_owned(),
                vault_path: Some(format!("{instance}.sqlite3")),
            },
            outcome,
        }
    }

    fn status(id: u64, instance: &str, outcome: AdminOutcome) -> AdminReport {
        let mut report = report(id, instance, outcome);
        report.request.op = AdminOp::Status;
        report.request.vault_path = None;
        report
    }

    fn record(records: &mut HashMap<String, AdminSlot>, report: AdminReport, keep: &[&str]) {
        let target = Some(format!("{}.sqlite3", report.request.instance_id));
        let protected: HashSet<String> = keep.iter().map(|id| (*id).to_owned()).collect();
        record_admin_report(records, report, target, AdminReportKind::Final, &protected);
    }

    fn record_provisional(
        records: &mut HashMap<String, AdminSlot>,
        report: AdminReport,
        keep: &[&str],
    ) {
        let target = Some(format!("{}.sqlite3", report.request.instance_id));
        let protected: HashSet<String> = keep.iter().map(|id| (*id).to_owned()).collect();
        record_admin_report(
            records,
            report,
            target,
            AdminReportKind::Provisional,
            &protected,
        );
    }

    fn approved() -> AdminOutcome {
        AdminOutcome::Answered(AdminResult::Approved {
            generation: "g2".into(),
            mode: crate::admin::VaultMode::Plain,
        })
    }

    fn effects(credentials: crate::admin::CredentialEffect) -> crate::admin::Effects {
        crate::admin::Effects {
            approval: crate::admin::ApprovalEffect::Unchanged,
            credentials: Some(credentials),
            instance_dir: None,
        }
    }

    /// The results R2-02 and R2-03 protect: not known to be done, or known to be part done.
    fn important() -> Vec<AdminOutcome> {
        use crate::admin::CredentialEffect;
        vec![
            AdminOutcome::Unknown(Unknown::TimedOut),
            AdminOutcome::Answered(AdminResult::Partial {
                code: "partial".into(),
                effects: effects(CredentialEffect::Remain),
            }),
            AdminOutcome::Answered(AdminResult::Failed {
                code: "credentials".into(),
                effects: Some(effects(CredentialEffect::Unknown)),
            }),
        ]
    }

    fn changed_id(records: &HashMap<String, AdminSlot>, id: &str) -> Option<u64> {
        records[id].changed.as_ref().map(AdminRecord::id)
    }

    #[test]
    fn change_results_remain_isolated_per_instance_and_older_duplicates_do_not_replace() {
        let mut records = HashMap::new();
        record(
            &mut records,
            report(10, "A", AdminOutcome::Unknown(Unknown::TimedOut)),
            &[],
        );
        record(&mut records, report(11, "B", approved()), &[]);
        record_admin_report(
            &mut records,
            report(9, "A", AdminOutcome::Unknown(Unknown::Crashed(1))),
            Some("old-A.sqlite3".into()),
            AdminReportKind::Final,
            &HashSet::new(),
        );
        let a = records["A"].changed.as_ref().unwrap();
        assert_eq!(a.id(), 10);
        assert_eq!(a.saved_target.as_deref(), Some("A.sqlite3"));
        assert!(matches!(
            a.report.outcome,
            AdminOutcome::Unknown(Unknown::TimedOut)
        ));
        assert_eq!(changed_id(&records, "B"), Some(11));
        assert!(records["A"].attempt.is_none() && records["B"].attempt.is_none());
    }

    /// R2-03: an attempt of another request that changed nothing (not started for any reason,
    /// rejected, a status) never takes the place of an `Unknown`, a `Partial` or a `Failed`; it is
    /// shown beside it, as the latest attempt.
    #[test]
    fn an_attempt_that_changed_nothing_never_replaces_an_important_result() {
        let nothing = [
            AdminOutcome::NotStarted(NotStarted::SettingsChanged),
            AdminOutcome::NotStarted(NotStarted::Cancelled),
            AdminOutcome::NotStarted(NotStarted::ControllerEnded),
            AdminOutcome::NotStarted(NotStarted::Unavailable),
            AdminOutcome::NotStarted(NotStarted::Request(
                crate::admin::RequestError::VaultPathRequired,
            )),
            AdminOutcome::Answered(AdminResult::Rejected {
                code: "vault_missing".into(),
            }),
        ];
        for kept in important() {
            assert!(kept.may_have_changed(AdminOp::Approve), "{kept:?}");
            for later in &nothing {
                let mut records = HashMap::new();
                record(&mut records, report(10, "A", kept.clone()), &["A"]);
                record(&mut records, report(11, "B", approved()), &["B"]);
                record(&mut records, report(12, "A", later.clone()), &["A"]);
                let slot = &records["A"];
                assert_eq!(slot.changed.as_ref().unwrap().report.outcome, kept);
                assert_eq!(slot.attempt.as_ref().unwrap().report.outcome, *later);
                let (shown, attempt) = slot.shown();
                assert_eq!(shown.unwrap().id(), 10, "{kept:?} {later:?}");
                assert_eq!(attempt.unwrap().id(), 12);
                // The other instance is untouched.
                assert_eq!(changed_id(&records, "B"), Some(11));
                assert!(records["B"].attempt.is_none());
            }
            // A status, answered or failed, is read-only: it settles nothing either.
            for answer in [
                AdminOutcome::Answered(AdminResult::Status(crate::admin::StatusReport {
                    approval: crate::admin::Relation::ThisTarget,
                    generation: Some("g".into()),
                    mode: None,
                    target: crate::admin::TargetState::Present,
                })),
                AdminOutcome::Answered(AdminResult::Failed {
                    code: "status".into(),
                    effects: None,
                }),
                AdminOutcome::Unknown(Unknown::Malformed),
            ] {
                let mut records = HashMap::new();
                record(&mut records, report(10, "A", kept.clone()), &["A"]);
                record(&mut records, status(11, "A", answer), &["A"]);
                assert_eq!(records["A"].changed.as_ref().unwrap().report.outcome, kept);
            }
        }
    }

    /// R2-03: the same request's own late answer (accepted once by the tracker) replaces its
    /// provisional `Unknown`; an older request's never replaces a newer one's; a newer request's
    /// result that may have changed something settles the instance's results.
    #[test]
    fn the_same_requests_late_answer_replaces_its_provisional_unknown_and_older_ones_never() {
        let mut records = HashMap::new();
        record_provisional(
            &mut records,
            report(5, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A"],
        );
        record(
            &mut records,
            report(
                6,
                "A",
                AdminOutcome::NotStarted(NotStarted::ControllerEnded),
            ),
            &["A"],
        );
        record(&mut records, report(5, "A", approved()), &["A"]);
        assert!(records["A"].provisional.is_none());
        assert_eq!(
            records["A"].changed.as_ref().unwrap().report.outcome,
            approved()
        );
        assert_eq!(records["A"].attempt.as_ref().unwrap().id(), 6, "kept");
        // An older request's result never comes back over it.
        record(
            &mut records,
            report(4, "A", AdminOutcome::Unknown(Unknown::Crashed(3))),
            &["A"],
        );
        record(
            &mut records,
            report(3, "A", AdminOutcome::NotStarted(NotStarted::Cancelled)),
            &["A"],
        );
        assert_eq!(changed_id(&records, "A"), Some(5));
        assert_eq!(records["A"].attempt.as_ref().unwrap().id(), 6);
        // A provisional Unknown whose late answer is a refusal: it changed nothing after all.
        let mut records = HashMap::new();
        record_provisional(
            &mut records,
            report(7, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A"],
        );
        record(
            &mut records,
            report(
                7,
                "A",
                AdminOutcome::Answered(AdminResult::Rejected { code: "x".into() }),
            ),
            &["A"],
        );
        assert!(records["A"].provisional.is_none());
        assert!(records["A"].changed.is_none());
        assert_eq!(records["A"].attempt.as_ref().unwrap().id(), 7);
        // A newer request that may have changed something settles both.
        record(
            &mut records,
            report(8, "A", AdminOutcome::Unknown(Unknown::TimedOut)),
            &["A"],
        );
        record(
            &mut records,
            report(
                9,
                "A",
                AdminOutcome::NotStarted(NotStarted::SettingsChanged),
            ),
            &["A"],
        );
        record(&mut records, report(10, "A", approved()), &["A"]);
        assert_eq!(changed_id(&records, "A"), Some(10));
        assert!(records["A"].attempt.is_none());
    }

    /// R3-01: a provisional `Unknown(ControllerEnded)` on request 11 never discards an earlier
    /// unresolved result (`Partial`, `Unknown`, `Failed` with unknown effects) on request 10; when
    /// request 11's own late `NotStarted` or `Rejected` arrives, request 10 re-emerges intact and
    /// request 11 is shown as the latest attempt.
    #[test]
    fn provisional_unknown_preserves_prior_important_result_when_late_answer_changed_nothing() {
        use crate::admin::CredentialEffect;
        let partial = AdminOutcome::Answered(AdminResult::Partial {
            code: "partial".into(),
            effects: effects(CredentialEffect::Remain),
        });
        let unknown = AdminOutcome::Unknown(Unknown::TimedOut);
        let failed_unknown = AdminOutcome::Answered(AdminResult::Failed {
            code: "credentials".into(),
            effects: Some(effects(CredentialEffect::Unknown)),
        });
        let not_started = AdminOutcome::NotStarted(NotStarted::SettingsChanged);
        let rejected = AdminOutcome::Answered(AdminResult::Rejected {
            code: "vault_missing".into(),
        });
        let cases = [
            (&partial, &not_started),
            (&partial, &rejected),
            (&unknown, &not_started),
            (&unknown, &rejected),
            (&failed_unknown, &not_started),
        ];
        for (prior, late) in cases {
            let mut records = HashMap::new();
            record_admin_report(
                &mut records,
                report(10, "A", prior.clone()),
                Some("prior-A.sqlite3".into()),
                AdminReportKind::Final,
                &HashSet::from(["A".to_owned()]),
            );
            record_admin_report(
                &mut records,
                report(11, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
                Some("A.sqlite3".into()),
                AdminReportKind::Provisional,
                &HashSet::from(["A".to_owned()]),
            );
            let slot = &records["A"];
            assert_eq!(slot.provisional.as_ref().unwrap().id(), 11);
            assert_eq!(slot.changed.as_ref().unwrap().id(), 10);
            assert_eq!(slot.changed.as_ref().unwrap().report.outcome, *prior);
            assert!(slot.unresolved());
            let (shown, attempt) = slot.shown();
            assert_eq!(shown.unwrap().id(), 11);
            assert!(matches!(
                shown.unwrap().report.outcome,
                AdminOutcome::Unknown(Unknown::ControllerEnded)
            ));
            assert!(attempt.is_none());

            record_admin_report(
                &mut records,
                report(11, "A", late.clone()),
                Some("A.sqlite3".into()),
                AdminReportKind::Final,
                &HashSet::from(["A".to_owned()]),
            );
            let slot = &records["A"];
            assert!(slot.provisional.is_none(), "{prior:?} -> {late:?}");
            let kept = slot.changed.as_ref().expect("prior changed must remain");
            assert_eq!(kept.id(), 10, "{prior:?} -> {late:?}");
            assert_eq!(kept.report.outcome, *prior);
            assert_eq!(kept.saved_target.as_deref(), Some("prior-A.sqlite3"));
            let latest = slot.attempt.as_ref().expect("late non-changing attempt");
            assert_eq!(latest.id(), 11);
            assert_eq!(latest.report.outcome, *late);
            let (shown, attempt) = slot.shown();
            assert_eq!(shown.unwrap().id(), 10);
            assert_eq!(shown.unwrap().report.outcome, *prior);
            assert_eq!(attempt.unwrap().id(), 11);
            assert_eq!(attempt.unwrap().report.outcome, *late);
        }
    }

    /// R3-01: when the same request's late answer may have changed state, the provisional entry is
    /// cleared and replaced by the settled outcome (including settled `Unknown`).
    #[test]
    fn provisional_unknown_resolves_to_confirmed_changing_outcome() {
        use crate::admin::CredentialEffect;
        let partial_prior = AdminOutcome::Answered(AdminResult::Partial {
            code: "prior_partial".into(),
            effects: effects(CredentialEffect::Remain),
        });
        let withdrawn = AdminOutcome::Answered(AdminResult::Withdrawn {
            approval: crate::admin::ApprovalEffect::Removed,
        });
        let partial_late = AdminOutcome::Answered(AdminResult::Partial {
            code: "late_partial".into(),
            effects: effects(CredentialEffect::Removed),
        });
        let failed_unknown = AdminOutcome::Answered(AdminResult::Failed {
            code: "late_failed".into(),
            effects: Some(effects(CredentialEffect::Unknown)),
        });
        let cases = [
            (&partial_prior, approved(), false),
            (
                &AdminOutcome::Unknown(Unknown::TimedOut),
                withdrawn.clone(),
                false,
            ),
            (&partial_prior, partial_late, true),
            (&partial_prior, failed_unknown, true),
            (
                &partial_prior,
                AdminOutcome::Unknown(Unknown::TimedOut),
                true,
            ),
            (
                &partial_prior,
                AdminOutcome::Unknown(Unknown::ControllerEnded),
                true,
            ),
        ];
        for (prior, late, expect_unresolved) in cases {
            let mut records = HashMap::new();
            record(&mut records, report(10, "A", prior.clone()), &["A"]);
            record_provisional(
                &mut records,
                report(11, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
                &["A"],
            );
            record(&mut records, report(11, "A", late.clone()), &["A"]);
            let slot = &records["A"];
            assert!(slot.provisional.is_none(), "{late:?}");
            assert!(slot.attempt.is_none(), "{late:?}");
            assert_eq!(slot.unresolved(), expect_unresolved, "{late:?}");
            let settled = slot.changed.as_ref().unwrap();
            assert_eq!(settled.id(), 11);
            assert_eq!(settled.report.outcome, late);
            let (shown, attempt) = slot.shown();
            assert_eq!(shown.unwrap().id(), 11);
            assert_eq!(shown.unwrap().report.outcome, late);
            assert!(attempt.is_none());
        }
    }

    /// R3-01: provisional entries respect request-id and instance-id correlation, tolerate no late
    /// answer or duplicates, work alongside a prior attempt, and integrate with `newest`,
    /// `unresolved`, and `ADMIN_REPORT_LIMIT` eviction.
    #[test]
    fn provisional_correlation_isolation_duplicates_prior_attempt_and_bounds() {
        use crate::admin::CredentialEffect;
        let partial = AdminOutcome::Answered(AdminResult::Partial {
            code: "partial".into(),
            effects: effects(CredentialEffect::Remain),
        });

        // 1. No late answer + unrelated IDs / other instance do not clear provisional or changed.
        let mut records = HashMap::new();
        record(&mut records, report(10, "A", partial.clone()), &["A", "B"]);
        record_provisional(
            &mut records,
            report(11, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A", "B"],
        );
        // Other instance B is completely independent.
        record(&mut records, report(20, "B", approved()), &["A", "B"]);
        assert_eq!(records["A"].provisional.as_ref().unwrap().id(), 11);
        assert_eq!(changed_id(&records, "A"), Some(10));
        // Older ID (9), prior ID (10), and different newer changing ID (12) leave provisional(11) intact.
        record(&mut records, report(9, "A", approved()), &["A", "B"]);
        record(&mut records, report(10, "A", approved()), &["A", "B"]);
        record(&mut records, report(12, "A", approved()), &["A", "B"]);
        assert_eq!(records["A"].provisional.as_ref().unwrap().id(), 11);
        assert_eq!(changed_id(&records, "A"), Some(10));
        assert_eq!(
            records["A"].changed.as_ref().unwrap().report.outcome,
            partial
        );
        assert_eq!(records["A"].shown().0.unwrap().id(), 11);
        // Newer non-changing attempt (12) does not clear provisional(11) either.
        record(
            &mut records,
            report(
                12,
                "A",
                AdminOutcome::NotStarted(NotStarted::ControllerEnded),
            ),
            &["A", "B"],
        );
        assert_eq!(records["A"].provisional.as_ref().unwrap().id(), 11);
        assert_eq!(changed_id(&records, "A"), Some(10));
        let (shown, attempt) = records["A"].shown();
        assert_eq!(shown.unwrap().id(), 11);
        assert_eq!(attempt.unwrap().id(), 12);

        // 2. Duplicate legitimate late answers do not corrupt state.
        let mut records = HashMap::new();
        record(&mut records, report(10, "A", partial.clone()), &["A"]);
        record_provisional(
            &mut records,
            report(11, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A"],
        );
        let ns = AdminOutcome::NotStarted(NotStarted::SettingsChanged);
        record(&mut records, report(11, "A", ns.clone()), &["A"]);
        record(&mut records, report(11, "A", ns.clone()), &["A"]);
        record(&mut records, report(11, "A", approved()), &["A"]);
        assert!(records["A"].provisional.is_none());
        assert_eq!(changed_id(&records, "A"), Some(10));
        assert_eq!(records["A"].attempt.as_ref().unwrap().id(), 11);
        assert_eq!(records["A"].attempt.as_ref().unwrap().report.outcome, ns);

        let mut records = HashMap::new();
        record(&mut records, report(10, "A", partial.clone()), &["A"]);
        record_provisional(
            &mut records,
            report(11, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A"],
        );
        record(&mut records, report(11, "A", approved()), &["A"]);
        record(
            &mut records,
            report(
                11,
                "A",
                AdminOutcome::Answered(AdminResult::Rejected { code: "dup".into() }),
            ),
            &["A"],
        );
        record(&mut records, report(11, "A", partial.clone()), &["A"]);
        assert!(records["A"].provisional.is_none());
        assert_eq!(changed_id(&records, "A"), Some(11));
        assert_eq!(
            records["A"].changed.as_ref().unwrap().report.outcome,
            approved()
        );
        assert!(records["A"].attempt.is_none());

        // 3. Prior attempt exists alongside prior changed before provisional 12.
        let mut records = HashMap::new();
        record(&mut records, report(10, "A", partial.clone()), &["A"]);
        record(
            &mut records,
            report(
                11,
                "A",
                AdminOutcome::NotStarted(NotStarted::SettingsChanged),
            ),
            &["A"],
        );
        record_provisional(
            &mut records,
            report(12, "A", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["A"],
        );
        let (shown, attempt) = records["A"].shown();
        assert_eq!(shown.unwrap().id(), 12);
        assert!(
            attempt.is_none(),
            "older attempt 11 stays hidden behind provisional 12"
        );
        assert_eq!(records["A"].attempt.as_ref().unwrap().id(), 11);
        // Late NotStarted(12): keeps changed(10), updates attempt to 12.
        let mut not_started_case = records.clone();
        record(
            &mut not_started_case,
            report(12, "A", AdminOutcome::NotStarted(NotStarted::Cancelled)),
            &["A"],
        );
        assert!(not_started_case["A"].provisional.is_none());
        assert_eq!(changed_id(&not_started_case, "A"), Some(10));
        assert_eq!(not_started_case["A"].attempt.as_ref().unwrap().id(), 12);
        assert_eq!(not_started_case["A"].shown().0.unwrap().id(), 10);
        assert_eq!(not_started_case["A"].shown().1.unwrap().id(), 12);
        // Late Approved(12): promotes changed to 12 and clears older attempt(11).
        record(&mut records, report(12, "A", approved()), &["A"]);
        assert!(records["A"].provisional.is_none());
        assert_eq!(changed_id(&records, "A"), Some(12));
        assert!(records["A"].attempt.is_none());

        // 4. `newest`, `unresolved`, and `ADMIN_REPORT_LIMIT` treat provisional as unresolved/latest.
        let mut records = HashMap::new();
        record(
            &mut records,
            report(1, "settled_with_prov", approved()),
            &[],
        );
        record_provisional(
            &mut records,
            report(
                500,
                "settled_with_prov",
                AdminOutcome::Unknown(Unknown::ControllerEnded),
            ),
            &[],
        );
        assert!(records["settled_with_prov"].unresolved());
        assert_eq!(records["settled_with_prov"].newest(), 500);
        record_provisional(
            &mut records,
            report(
                5,
                "older_prov",
                AdminOutcome::Unknown(Unknown::ControllerEnded),
            ),
            &[],
        );
        for n in 0..((ADMIN_REPORT_LIMIT as u64) - 1) {
            record(
                &mut records,
                report(10 + n, &format!("s{n}"), approved()),
                &[],
            );
        }
        assert_eq!(records.len(), ADMIN_REPORT_LIMIT);
        assert!(records.contains_key("settled_with_prov"));
        assert!(records.contains_key("older_prov"));
        // Next settled record drops settled `s0`, not either provisional slot; then dropping one
        // more forces eviction between unresolved slots: older `older_prov` (5) goes before 500.
        record(&mut records, report(600, "new_s", approved()), &[]);
        assert!(!records.contains_key("s0"));
        assert!(records.contains_key("settled_with_prov"));
        assert!(records.contains_key("older_prov"));

        let mut unres_only = HashMap::new();
        record_provisional(
            &mut unres_only,
            report(
                5,
                "older_prov",
                AdminOutcome::Unknown(Unknown::ControllerEnded),
            ),
            &[],
        );
        record(&mut unres_only, report(1, "newer_prov", approved()), &[]);
        record_provisional(
            &mut unres_only,
            report(
                500,
                "newer_prov",
                AdminOutcome::Unknown(Unknown::ControllerEnded),
            ),
            &[],
        );
        for n in 0..((ADMIN_REPORT_LIMIT as u64) - 1) {
            record(
                &mut unres_only,
                report(10 + n, &format!("u{n}"), AdminOutcome::Unknown(Unknown::Io)),
                &[],
            );
        }
        assert_eq!(unres_only.len(), ADMIN_REPORT_LIMIT);
        assert!(!unres_only.contains_key("older_prov"));
        assert!(unres_only.contains_key("newer_prov"));

        // Protected provisional slot is never evicted even above ADMIN_REPORT_LIMIT.
        let mut prot = HashMap::new();
        record(&mut prot, report(1, "keep", approved()), &["keep"]);
        record_provisional(
            &mut prot,
            report(2, "keep", AdminOutcome::Unknown(Unknown::ControllerEnded)),
            &["keep"],
        );
        for n in 0..(ADMIN_REPORT_LIMIT as u64 + 5) {
            record(
                &mut prot,
                report(100 + n, &format!("x{n}"), approved()),
                &["keep"],
            );
        }
        assert!(prot.contains_key("keep"));
        assert_eq!(prot["keep"].provisional.as_ref().unwrap().id(), 2);
    }

    /// R2-02: whatever is recorded for other instances, the results of an instance in the settings
    /// in force are never dropped, an important one least of all; of the others, settled ones go
    /// before unresolved ones, the oldest first.
    #[test]
    fn the_results_of_instances_in_force_are_never_dropped_to_keep_the_bound() {
        for kept in important() {
            let mut records = HashMap::new();
            record(&mut records, report(1, "A", kept.clone()), &["A"]);
            for n in 0..(ADMIN_REPORT_LIMIT as u64 + 10) {
                record(
                    &mut records,
                    report(100 + n, &format!("x{n}"), approved()),
                    &["A"],
                );
                assert!(records.len() <= ADMIN_REPORT_LIMIT);
            }
            assert_eq!(records["A"].changed.as_ref().unwrap().report.outcome, kept);
            assert_eq!(changed_id(&records, "A"), Some(1));
        }
        // As many instances in force as a settings file may hold, each with an Unknown, and then
        // more instances' results than the bound: all of them stay.
        let in_force: Vec<String> = (0..crate::settings::MAX_INSTANCES)
            .map(|n| format!("in{n}"))
            .collect();
        let keep: Vec<&str> = in_force.iter().map(String::as_str).collect();
        let mut records = HashMap::new();
        for (n, id) in in_force.iter().enumerate() {
            record(
                &mut records,
                report(n as u64 + 1, id, AdminOutcome::Unknown(Unknown::TimedOut)),
                &keep,
            );
        }
        for n in 0..(ADMIN_REPORT_LIMIT as u64 * 2) {
            record(
                &mut records,
                report(1000 + n, &format!("x{n}"), approved()),
                &keep,
            );
        }
        assert_eq!(records.len(), ADMIN_REPORT_LIMIT);
        for id in &in_force {
            assert!(matches!(
                records[id].changed.as_ref().unwrap().report.outcome,
                AdminOutcome::Unknown(Unknown::TimedOut)
            ));
        }
        // Of the instances not in force, a settled result goes before an unresolved one, even an
        // older unresolved one.
        let mut records = HashMap::new();
        record(
            &mut records,
            report(1, "gone", AdminOutcome::Unknown(Unknown::TimedOut)),
            &[],
        );
        for n in 0..(ADMIN_REPORT_LIMIT as u64) {
            record(
                &mut records,
                report(10 + n, &format!("x{n}"), approved()),
                &[],
            );
        }
        assert_eq!(records.len(), ADMIN_REPORT_LIMIT);
        assert!(records.contains_key("gone"), "the unresolved one stays");
        assert!(!records.contains_key("x0"), "the oldest settled one went");
        // Only unresolved ones left to drop: the oldest goes.
        let mut records = HashMap::new();
        for n in 0..(ADMIN_REPORT_LIMIT as u64 + 1) {
            record(
                &mut records,
                report(10 + n, &format!("u{n}"), AdminOutcome::Unknown(Unknown::Io)),
                &[],
            );
        }
        assert_eq!(records.len(), ADMIN_REPORT_LIMIT);
        assert!(!records.contains_key("u0"));
    }

    /// R2-02: when every result held is of an instance that may not go (more instances than the
    /// bound, as in a transition between two settings with their old and new instances, or ones
    /// the manager still lists), none is dropped and the map stays above the bound, by at most
    /// those instances, until they leave; an instance that left the settings and came back.
    #[test]
    fn the_bound_waits_for_protected_instances_to_leave_and_an_instance_may_come_back() {
        let old: Vec<String> = (0..40).map(|n| format!("old{n}")).collect();
        let new: Vec<String> = (0..40).map(|n| format!("new{n}")).collect();
        let both: Vec<&str> = old.iter().chain(&new).map(String::as_str).collect();
        let mut records = HashMap::new();
        for (n, id) in old.iter().chain(&new).enumerate() {
            record(
                &mut records,
                report(n as u64 + 1, id, AdminOutcome::Unknown(Unknown::TimedOut)),
                &both,
            );
        }
        assert_eq!(records.len(), 80, "nothing in force is dropped");
        // A late answer for an instance in neither settings: it is kept too (just recorded).
        record(&mut records, report(500, "late", approved()), &both);
        assert_eq!(records.len(), 81);
        assert_eq!(changed_id(&records, "late"), Some(500));
        // The old settings' instances leave (and the manager no longer lists them): the next
        // record brings the map back to its bound, dropping only instances not in force.
        let now: Vec<&str> = new.iter().map(String::as_str).collect();
        record(&mut records, report(501, "new0", approved()), &now);
        assert_eq!(records.len(), ADMIN_REPORT_LIMIT);
        for id in &new {
            assert!(records.contains_key(id), "{id}");
        }
        assert!(
            !records.contains_key("late"),
            "settled, not in force: went first"
        );
        // An instance that left and was dropped comes back: its results start afresh.
        let gone = old.iter().find(|id| !records.contains_key(*id)).unwrap();
        record(
            &mut records,
            report(
                502,
                gone,
                AdminOutcome::NotStarted(NotStarted::SettingsChanged),
            ),
            &[gone.as_str()],
        );
        assert!(records[gone].changed.is_none());
        assert_eq!(records[gone].attempt.as_ref().unwrap().id(), 502);
    }
}
