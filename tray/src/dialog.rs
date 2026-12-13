//! The settings dialog's window (Issue #105, Slice 2C-2; its contents, Slice 2C-3): a modeless Win32
//! dialog made from a template built in memory (`CreateDialogIndirectParamW`; no resource compiler,
//! no other crate). It runs in the tray's own message loop (`ui` passes its messages through
//! `IsDialogMessageW`), so there is no nested modal loop of its own. It is modal for the user: `ui`
//! refuses every tray operation from the request on until this window is seen destroyed
//! (`uiflow::DialogFlow`).
//!
//! What it shows (Slice 2C-3, read only): the instances in the settings' order with their state
//! (a list view), and the selected one's details on three pages of a tab control (General, Access,
//! Connect), saved and applied settings side by side (`dialog_model`), with the overall state and
//! Close at the bottom. Every value is a read-only edit (it can be selected and scrolled, so a long
//! path is never lost by cutting it); nothing here saves, applies, starts or stops anything, and
//! there is no button that would. Close, Esc and the window's close button only *ask* to close
//! (`EVENT_CLOSE`): the UI decides and the window goes through `destroy`. Enter does nothing (no
//! default button: no later Save or Apply can be fired by it). The keyboard: Tab and Shift+Tab go
//! through the list, the shown page's fields, the status line and Close (the tab control holds the
//! pages, so Tab enters them rather than stopping on it); Ctrl+Tab / Ctrl+Shift+Tab and
//! Ctrl+PageDown / Ctrl+PageUp turn the pages (`page_key`), as in Windows' property sheets; the
//! arrows choose an instance in the list, or a page once the tab control has the focus (a click).
//!
//! What it knows comes from one place: the snapshot the UI thread offers (`offer`, made by the UI
//! from what it owns, `dialog_model::DialogSnapshot`), for one dialog generation. The UI posts a
//! notice after each new offer (`ui`'s `WM_DIALOG_REFRESH`, with the generation); the notice is
//! handled outside the UI's borrow and puts the latest offer on the window of that generation only
//! (`sync`), never on a later or an earlier one. A lost notice is made up for by the UI's existing
//! watch timer, which syncs too; an offer is withdrawn once the dialog is closing or closed, so a
//! late notice finds nothing.
//!
//! Ownership and re-entry. The dialog procedure is called synchronously by Windows from inside
//! `CreateDialogIndirectParamW`, `DestroyWindow`, `IsDialogMessageW` and from inside the control
//! calls made here (a list view tells its parent of a change while it is being changed). So it never
//! borrows the UI: what it knows is in the atomics below and in this thread's own `GUI` state, and
//! what it tells the UI is posted to the owner window (`WM_DIALOG_EVENT`, with the generation). The
//! `GUI` state is borrowed only to read or decide, never across a call that can come back here: the
//! work is planned under the borrow and carried out after it (`Plan`); a notification that finds it
//! borrowed is one of our own changes and is ignored.
//!
//! DPI (Per-Monitor V2, from the executable's manifest, `build.rs`): every position comes from
//! `dialog_layout`, from logical 96-DPI units and the DPI the window has now; `WM_DPICHANGED` takes
//! the new DPI and the window rectangle Windows suggests, makes the font for it, and lays the
//! controls out again (the window is not made again: its generation, selection, page and the logical
//! modality stay). The dialog manager's own DPI scaling is turned off for this window, so nothing is
//! scaled twice. Without a manifest (a build without the resource) the DPI is the system's and the
//! same code runs at it.
//!
//! Fonts: the system's message font (`NONCLIENTMETRICSW::lfMessageFont`) for the window's DPI. A
//! font made here is owned by the window's state and deleted once nothing uses it: after the controls
//! have been given the next one (a DPI change), or at the window's `WM_NCDESTROY` (its controls are
//! destroyed before it). The stock font, the fallback, is never deleted.
//!
//! What really happened to a generation's window is kept here too (review round 1, F-04), apart
//! from the reports: whether its creation has run, runs now, made it, failed, and whether it was
//! destroyed (`seen`). A report is only a reason for the UI to look; `seen` is what it looks at.

use crate::dialog_layout::{self as layout, Rect, RowKind};
use crate::dialog_model::{
    self as model, DialogSnapshot, InstanceSnapshot, ListRow, Resolution, Settled, Writable, TABS,
};
use crate::draft::{self, Draft, DraftInstance, Field};
use crate::fault::{self, Fault};
use crate::i18n::{fill, t, Key, Lang};
use crate::settings::{Disk, SaveOutcome, Settings};
use crate::uiflow::DialogSeen;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{
    AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, DrawTextW, GetDC, GetDeviceCaps, GetMonitorInfoW,
    GetStockObject, GetTextMetricsW, MapWindowPoints, MonitorFromPoint, MonitorFromWindow,
    RedrawWindow, ReleaseDC, SelectObject, DEFAULT_GUI_FONT, DT_CALCRECT, DT_EXPANDTABS,
    DT_NOPREFIX, DT_WORDBREAK, HFONT, LOGPIXELSY, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW,
    TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    SetScrollInfo, LVCOLUMNW, LVITEMW, LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVN_ITEMCHANGED, NMHDR, NMLISTVIEW, TCITEMW,
    TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE, TCN_SELCHANGING,
    WC_LISTVIEWW, WC_TABCONTROLW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateDialogIndirectParamW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetAncestor, GetClientRect, GetCursorPos, GetDlgItem, GetNextDlgTabItem, GetParent,
    GetScrollInfo, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IsChild, LoadCursorW, LoadIconW, MoveWindow, PostMessageW, RegisterClassExW,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, BM_GETCHECK, BM_SETCHECK, DLGTEMPLATE, DWLP_MSGRESULT, GA_ROOT,
    GWLP_USERDATA, IDC_ARROW, MINMAXINFO, MSG, NONCLIENTMETRICSW, SB_BOTTOM, SB_LINEDOWN,
    SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT,
    SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SM_CXVSCROLL, SPI_GETNONCLIENTMETRICS,
    SPI_GETWHEELSCROLLLINES, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOZORDER, SW_HIDE,
    SW_SHOW, SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_GETDLGCODE,
    WM_GETMINMAXINFO, WM_INITDIALOG, WM_KEYDOWN, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NEXTDLGCTL,
    WM_NOTIFY, WM_SETFONT, WM_SETICON, WM_SIZE, WM_SYSKEYDOWN, WM_VSCROLL, WNDCLASSEXW,
};

/// Posted to the owner (the tray's hidden window): `wparam` the generation, `lparam` an `EVENT_*`.
pub const WM_DIALOG_EVENT: u32 = WM_APP + 7;
/// The window of the generation was made (reported by the code that made it).
pub const EVENT_CREATED: isize = 1;
/// It could not be made.
pub const EVENT_CREATE_FAILED: isize = 2;
/// Close, Esc or the window's close button: the user asks to close it.
pub const EVENT_CLOSE: isize = 3;
/// Its window was destroyed (`WM_NCDESTROY`).
pub const EVENT_DESTROYED: isize = 4;

/// What Enter sends a dialog with no default button: never acted on (no Save or Apply by Enter;
/// OK has an id of its own, `ids::OK`, so Enter is never OK).
pub const IDOK: usize = 1;
/// Cancel and Esc.
pub const IDCANCEL: usize = 2;
/// Slice 2C-4: the dialog asks the UI to save its draft (`take_save`).
pub const EVENT_SAVE: isize = 5;
pub const EVENT_SELECTION: isize = 6;
pub const EVENT_ADMIN: isize = 7;
pub const EVENT_CONNECT: isize = 8;
pub const EVENT_ORPHAN_RECOVERY: isize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminAction {
    Regenerate,
    Status,
    Approve,
    Withdraw,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminAsk {
    pub generation: u64,
    pub action: AdminAction,
    pub instance_id: String,
    pub saved_target: String,
    pub revision: u64,
    pub selection_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminSelection {
    pub generation: u64,
    pub instance_id: String,
    pub saved_target: String,
    pub revision: u64,
    pub epoch: u64,
}

/// The dialog's control ids, all of them here; none is used twice (`all`, tested).
pub mod ids {
    /// The Cancel button (Esc arrives as it): the one that closes the dialog.
    pub const CLOSE: i32 = super::IDCANCEL as i32;
    pub const LIST_LABEL: i32 = 100;
    pub const LIST: i32 = 101;
    pub const TAB: i32 = 102;
    pub const STATUS: i32 = 103;
    /// The text on the page area when there is no instance, or none is selected.
    pub const EMPTY: i32 = 104;
    /// Slice 2C-4: OK (save and close; never `IDOK`, which Enter sends), Apply, Add, the taking
    /// back of an added instance, and the line of the draft's state.
    pub const OK: i32 = 105;
    pub const APPLY: i32 = 106;
    pub const ADD: i32 = 107;
    pub const DISCARD: i32 = 108;
    pub const NOTICE: i32 = 109;
    pub const RECOVER: i32 = 110;
    /// UAT-11-B2: the page area that scrolls, the tab control's child and the parent of every
    /// page's controls.
    pub const PAGES: i32 = 111;
    /// Page `page`'s row `row`: its label (a note's text) is part 0, its values (the header's two
    /// titles) parts 1 and 2 (an editable row's draft is part 1), the name of a two-value row's
    /// second value (for screen readers) part 3, and a row's button (the target's Browse) part 4.
    /// The page's controls are children of the page area (`PAGES`), the tab control's child.
    pub const fn page(page: usize, row: usize, part: usize) -> i32 {
        1000 + 100 * page as i32 + PARTS as i32 * row as i32 + part as i32
    }

    /// Ids per row.
    pub const PARTS: usize = 5;

    /// Every id the dialog uses.
    pub fn all() -> Vec<i32> {
        let mut all = vec![
            CLOSE, LIST_LABEL, LIST, TAB, STATUS, EMPTY, OK, APPLY, ADD, DISCARD, NOTICE, RECOVER,
            PAGES,
        ];
        for (page_at, (tab, _)) in crate::dialog_model::TABS.iter().enumerate() {
            for row in 0..crate::dialog_model::rows(*tab).len() {
                for part in 0..PARTS {
                    all.push(page(page_at, row, part));
                }
            }
        }
        all
    }
}

/// The owner window the events go to.
static OWNER: AtomicUsize = AtomicUsize::new(0);
/// The dialog's window while it exists, and its generation.
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static CURRENT_GENERATION: AtomicU64 = AtomicU64::new(0);
static ORPHAN_RECOVERY_ASK: Mutex<Option<OrphanRecoveryAsk>> = Mutex::new(None);
/// How many dialog windows were made, and how many exist now (for the self-test and the exit log:
/// never more than one, none left at the end).
static MADE: AtomicU64 = AtomicU64::new(0);
static ALIVE: AtomicU64 = AtomicU64::new(0);
/// The most dialog windows that ever existed at once (never more than one).
static PEAK: AtomicU64 = AtomicU64::new(0);
/// The last creation that was attempted: its generation and what became of it (`ATTEMPT_*`).
static ATTEMPT_GENERATION: AtomicU64 = AtomicU64::new(0);
static ATTEMPT: AtomicU8 = AtomicU8::new(ATTEMPT_NONE);
const ATTEMPT_NONE: u8 = 0;
const ATTEMPT_RUNNING: u8 = 1;
const ATTEMPT_MADE: u8 = 2;
const ATTEMPT_FAILED: u8 = 3;
const ATTEMPT_DESTROYED: u8 = 4;
/// `BN_CLICKED`: the only notification of Close that closes the dialog.
const BN_CLICKED: usize = 0;
/// Fonts made here and not yet deleted (the self-test checks that none is left, and that a DPI
/// change leaves exactly one).
static FONTS_OWNED: AtomicI64 = AtomicI64::new(0);
/// How many snapshots were put on a window, and the DPI the window is laid out for now (self-test).
static UPDATES: AtomicU64 = AtomicU64::new(0);
static LAID_OUT_DPI: AtomicU32 = AtomicU32::new(0);
/// The control the last window shown was given the focus on (self-test: with another program in
/// the foreground Windows may not activate the dialog, and its thread then reports no focus).
static FIRST_FOCUS: AtomicUsize = AtomicUsize::new(0);

/// The latest snapshot the UI offered, for the dialog of one generation, and its number.
struct Offer {
    generation: u64,
    version: u64,
    snapshot: Rc<DialogSnapshot>,
}

thread_local! {
    static OFFER: RefCell<Option<Offer>> = const { RefCell::new(None) };
    static OFFERS: Cell<u64> = const { Cell::new(0) };
    /// The window's own state (its controls, font, DPI, selection), while it exists.
    static GUI: RefCell<Option<Gui>> = const { RefCell::new(None) };
    /// Set while this module changes the list itself: the list's notifications are ours, ignored
    /// (set and restored by `Ours`, so that a nested change never clears an outer one's).
    static OURS: Cell<bool> = const { Cell::new(false) };
    /// The dialog's window is being destroyed (from its WM_DESTROY to its WM_NCDESTROY): its
    /// controls' notifications are not acted on.
    static DYING: Cell<bool> = const { Cell::new(false) };
    /// The language of the window being made (read in its `WM_INITDIALOG`).
    static MAKING: Cell<Option<Lang>> = const { Cell::new(None) };
    /// The save the dialog asks for (Slice 2C-4): put here, then `EVENT_SAVE` is posted; the UI
    /// takes it under its borrow (`take_save`). One at a time.
    static SAVE_ASK: RefCell<Option<SaveAsk>> = const { RefCell::new(None) };
    static ADMIN_ASK: RefCell<Option<AdminAsk>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrphanRecoveryAsk {
    pub(crate) generation: u64,
    pub(crate) instance_id: String,
}

pub(crate) fn take_orphan_recovery(generation: u64) -> Option<OrphanRecoveryAsk> {
    let mut slot = ORPHAN_RECOVERY_ASK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|ask| ask.generation == generation)
    {
        slot.take()
    } else {
        None
    }
}

fn clear_orphan_recovery(generation: u64) {
    let mut slot = ORPHAN_RECOVERY_ASK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|ask| ask.generation == generation)
    {
        *slot = None;
    }
}

fn store_orphan_recovery(ask: OrphanRecoveryAsk) -> bool {
    let mut slot = ORPHAN_RECOVERY_ASK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return false;
    }
    *slot = Some(ask);
    true
}

pub fn take_admin(generation: u64) -> Option<AdminAsk> {
    // R2-04: only a request of this generation is taken; one of another generation stays where
    // it is (an old generation's late event never drops a newer request, its lock or its ack).
    ADMIN_ASK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|ask| ask.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    })
}

pub fn admin_waiting() -> Option<u64> {
    ADMIN_ASK.with(|slot| slot.borrow().as_ref().map(|ask| ask.generation))
}

fn clear_admin_ask(generation: u64) {
    ADMIN_ASK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|ask| ask.generation == generation)
        {
            *slot = None;
        }
    });
}

pub fn admin_selection(generation: u64) -> Option<AdminSelection> {
    if !is_alive(generation) {
        return None;
    }
    with_gui(|gui| {
        let listed = gui.selected_listed()?;
        let shot = gui.snapshot.as_ref()?;
        Some(AdminSelection {
            generation,
            instance_id: listed.status.id.clone(),
            saved_target: listed.status.saved.vault_path.clone(),
            revision: shot.revision,
            epoch: gui.selection_epoch,
        })
    })
    .flatten()
}

pub(crate) fn orphan_recovery_matches_current(generation: u64, id: &str) -> bool {
    if !is_alive(generation) {
        return false;
    }
    with_gui(|gui| {
        let Some(shot) = gui.snapshot.as_ref() else {
            return false;
        };
        let displayed = displayed_orphan_target_for_generation(
            generation,
            CURRENT_GENERATION.load(Ordering::SeqCst),
            shot,
        );
        let allowed = shot.controller == model::ControllerHealth::Live
            && shot.edit.writable == Writable::Yes
            && !shot.admin.busy
            && !shot.deleting
            && shot.deletions_available
            && !gui.draft.as_ref().is_some_and(Draft::dirty)
            && gui.confirm.is_none()
            && !gui.admin_requesting
            && gui.saving.is_none();
        allowed
            && model::orphan_recovery_target_matches(shot, id)
            && displayed == Some(id)
            && gui.orphan_recovery_target_if_notice_visible() == Some(id)
    })
    .unwrap_or(false)
}

fn capture_orphan_recovery(dialog: HWND) {
    let generation = generation_of(dialog);
    if generation == 0 || !is_alive(generation) {
        return;
    }
    let ask = with_gui(|gui| {
        let shot = gui.snapshot.as_ref()?;
        let displayed = displayed_orphan_target_for_generation(
            generation,
            CURRENT_GENERATION.load(Ordering::SeqCst),
            shot,
        )?;
        let id = gui.orphan_recovery_target_if_notice_visible()?;
        if displayed != id {
            return None;
        }
        let allowed = shot.controller == model::ControllerHealth::Live
            && shot.edit.writable == Writable::Yes
            && !shot.admin.busy
            && !shot.deleting
            && shot.deletions_available
            && !gui.draft.as_ref().is_some_and(Draft::dirty)
            && gui.confirm.is_none()
            && !gui.admin_requesting
            && gui.saving.is_none();
        allowed.then(|| OrphanRecoveryAsk {
            generation,
            instance_id: id.to_owned(),
        })
    })
    .flatten();
    let Some(ask) = ask else { return };
    if !store_orphan_recovery(ask.clone()) {
        return;
    }
    if !post(dialog, EVENT_ORPHAN_RECOVERY) {
        let mut slot = ORPHAN_RECOVERY_ASK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref() == Some(&ask) {
            *slot = None;
        }
    }
}

fn displayed_orphan_target_for_generation(
    requested: u64,
    current: u64,
    snapshot: &DialogSnapshot,
) -> Option<&str> {
    (requested == current)
        .then(|| model::displayed_orphan_target(snapshot))
        .flatten()
}

const CONNECT_PAGE: usize = 2;
const CONNECT_ACTIONS: usize = 7;
const CONNECT_TOKEN: usize = 8;
const CONNECT_CONFIRM_NOTE: usize = 10;

#[derive(PartialEq, Eq)]
pub(crate) struct ConnectContext {
    pub selection: AdminSelection,
    epoch: u64,
    pub approval: Option<String>,
    pub running: crate::state::RunningGeneration,
    launch: Option<crate::state::LaunchId>,
}

#[derive(PartialEq, Eq)]
pub(crate) enum ConnectAction {
    Endpoint,
    Show,
    Copy,
    Regenerate,
}

thread_local! {
    static CONNECT_EPOCH: Cell<u64> = const { Cell::new(0) };
    static CONNECT_ASK: RefCell<Option<(ConnectContext, ConnectAction)>> = const { RefCell::new(None) };
    static TOKEN_DISPLAY: RefCell<Option<ConnectContext>> = const { RefCell::new(None) };
}

pub(crate) fn connect_context(generation: u64) -> Option<ConnectContext> {
    if CLOSING.load(Ordering::SeqCst) {
        return None;
    }
    let selection = admin_selection(generation)?;
    with_gui(|gui| {
        let listed = gui.selected_listed()?;
        if gui.page != CONNECT_PAGE || !gui.saved_in_basis(&selection.instance_id) {
            return None;
        }
        let shot = gui.snapshot.as_ref()?;
        let approval = match gui.admin_view().map(|view| &view.state) {
            Some(model::ApprovalView::Known(report))
                if report.approval == crate::admin::Relation::ThisTarget
                    && shot.controller == model::ControllerHealth::Live
                    && !shot.admin.changing
                    && !shot.admin.controller_ended
                    && shot.edit.writable == Writable::Yes
                    && gui.saving.is_none()
                    && listed.status.deletion_block.is_none() =>
            {
                report.generation.clone()
            }
            _ => None,
        };
        Some(ConnectContext {
            selection,
            epoch: CONNECT_EPOCH.with(Cell::get),
            approval,
            running: listed.status.snapshot.generation.clone(),
            launch: listed.status.snapshot.launch,
        })
    })
    .flatten()
}

pub(crate) fn take_connect(generation: u64) -> Option<(ConnectContext, ConnectAction)> {
    CONNECT_ASK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(ctx, _)| ctx.selection.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    })
}

fn token_text(value: Option<&str>, hiding: bool) {
    if let Some((lang, label, button)) = with_gui(|gui| {
        (
            gui.lang,
            gui.pages[CONNECT_PAGE][CONNECT_TOKEN].label,
            gui.pages[CONNECT_PAGE][CONNECT_ACTIONS].values[0],
        )
    }) {
        let mut text = value.map_or_else(|| wide(&t(lang, Key::BearerToken)), wide);
        let action = wide(&t(
            lang,
            if hiding {
                Key::HideToken
            } else {
                Key::ShowToken
            },
        ));
        // SAFETY: both are controls of this dialog and the buffers outlive the calls.
        unsafe {
            SetWindowTextW(label, text.as_ptr());
            SetWindowTextW(button, action.as_ptr());
        }
        text.fill(0);
        std::hint::black_box(text);
    }
}

pub(crate) fn clear_connect() {
    CONNECT_EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
    CONNECT_ASK.with(|slot| {
        slot.take();
    });
    if TOKEN_DISPLAY.with(|slot| slot.take().is_some()) {
        token_text(None, false);
    }
}

pub(crate) fn invalidate_for_regeneration() {
    // Approval generation is deliberately unchanged by regeneration.
    clear_connect();
}

#[cfg(test)]
#[test]
fn regeneration_expires_old_token_requests_with_the_same_approval() {
    let context = || ConnectContext {
        selection: AdminSelection {
            generation: 1,
            instance_id: "A".into(),
            saved_target: "saved".into(),
            revision: 2,
            epoch: 1,
        },
        epoch: CONNECT_EPOCH.with(Cell::get),
        approval: Some("unchanged".into()),
        running: crate::state::RunningGeneration::None,
        launch: None,
    };
    let pending = context();
    CONNECT_ASK.with(|slot| *slot.borrow_mut() = Some((context(), ConnectAction::Copy)));
    TOKEN_DISPLAY.with(|slot| *slot.borrow_mut() = Some(context()));
    invalidate_for_regeneration();
    assert!(!connect_result_current(Some(&context()), &pending));
    assert!(take_connect(1).is_none());
    assert!(TOKEN_DISPLAY.with(|slot| slot.borrow().is_none()));
}

pub(crate) fn show_token(context: ConnectContext, token: &crate::connect::Secret) {
    token_text(Some(token.as_str()), true);
    TOKEN_DISPLAY.with(|slot| *slot.borrow_mut() = Some(context));
}

pub(crate) fn connect_notice(key: Key) {
    if let Some(plan) = with_gui(|gui| {
        gui.message = Some(t(gui.lang, key));
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        plan
    }) {
        run(plan);
    }
}

pub(crate) fn connect_result_current(
    current: Option<&ConnectContext>,
    request: &ConnectContext,
) -> bool {
    current == Some(request)
}

#[cfg(test)]
#[test]
fn expired_connection_result_cannot_drive_display_or_copy() {
    let context = |epoch, selection_epoch, approval: &str| ConnectContext {
        selection: AdminSelection {
            generation: 1,
            instance_id: "A".into(),
            saved_target: "saved".into(),
            revision: 2,
            epoch: selection_epoch,
        },
        epoch,
        approval: Some(approval.into()),
        running: crate::state::RunningGeneration::None,
        launch: None,
    };
    let original = context(1, 1, "generation");
    assert!(connect_result_current(Some(&original), &original));
    assert!(!connect_result_current(None, &original));
    assert!(!connect_result_current(
        Some(&context(2, 1, "generation")),
        &original
    ));
    assert!(!connect_result_current(
        Some(&context(1, 2, "generation")),
        &original
    ));
    assert!(!connect_result_current(
        Some(&context(1, 1, "new approval")),
        &original
    ));
}

fn on_connect_button(dialog: HWND, action: ConnectAction) {
    let generation = generation_of(dialog);
    let Some(context) = connect_context(generation) else {
        return;
    };
    if with_gui(|gui| gui.confirm.is_some()).unwrap_or(true) {
        if action == ConnectAction::Endpoint {
            on_regeneration_button(dialog, true);
        }
        return;
    }
    if action == ConnectAction::Show && TOKEN_DISPLAY.with(|slot| slot.borrow().is_some()) {
        clear_connect();
        return;
    }
    if CONNECT_ASK.with(|slot| slot.borrow().is_some()) {
        return;
    }
    if action == ConnectAction::Show && context.approval.is_some() {
        // Also acts as Hide while the result is still in flight.
        token_text(None, true);
        TOKEN_DISPLAY.with(|slot| *slot.borrow_mut() = connect_context(generation));
    }
    CONNECT_ASK.with(|slot| *slot.borrow_mut() = Some((context, action)));
    if !post(dialog, EVENT_CONNECT) {
        clear_connect();
    }
}

pub(crate) fn regeneration_allowed(generation: u64) -> bool {
    connect_context(generation).is_some_and(|ctx| ctx.approval.is_some())
        && with_gui(|gui| gui.regeneration_allowed()).unwrap_or(false)
}

fn on_regeneration_button(dialog: HWND, back: bool) {
    if CONNECT_ASK.with(|slot| slot.borrow().is_some()) {
        return;
    }
    // R2-01: carried out only as it is measured right now (as the Access page's, above).
    if !back && with_gui(|gui| gui.regeneration_context.is_some()).unwrap_or(false) {
        relayout(dialog);
    }
    let mut reveal_to = None;
    let generation = generation_of(dialog);
    let context = connect_context(generation);
    let allowed = regeneration_allowed(generation);
    let decision = with_gui(|gui| {
        let mut posted = None;
        if gui.regeneration_context.is_some() {
            if back || !allowed || gui.regeneration_context != context {
                gui.confirm = None;
                gui.regeneration_context = None;
            } else if gui.confirm_ready()
                && !gui.confirm_shown_now()
                && !CONNECT_ASK.with(|slot| slot.borrow().is_some())
            {
                // UAT-11-B2: as on the Access page: scrolled into view, to be confirmed again.
                gui.message = Some(t(gui.lang, Key::AdminConfirmScroll));
                reveal_to = gui.confirm_reveal();
            } else if gui.confirm_ready() && !CONNECT_ASK.with(|slot| slot.borrow().is_some()) {
                gui.clear_scroll_hint();
                let context = gui
                    .regeneration_context
                    .take()
                    .expect("confirmation context");
                gui.confirm = None;
                CONNECT_ASK
                    .with(|slot| *slot.borrow_mut() = Some((context, ConnectAction::Regenerate)));
                posted = Some(EVENT_CONNECT);
            } else {
                gui.message = Some(t(gui.lang, Key::AdminConfirmResize));
            }
        } else if !back && allowed && gui.confirm.is_none() {
            let ctx = context.expect("eligible selection");
            let selection = &ctx.selection;
            gui.confirm = Some(AdminAsk {
                generation,
                action: AdminAction::Regenerate,
                instance_id: selection.instance_id.clone(),
                saved_target: selection.saved_target.clone(),
                revision: selection.revision,
                selection_epoch: selection.epoch,
            });
            gui.regeneration_context = Some(ctx);
            gui.confirm_fits = false;
            gui.confirm_measured = None;
            gui.message = None;
        } else {
            return Decision::Nothing;
        }
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        Decision::Plan(Box::new(plan), posted)
    })
    .unwrap_or(Decision::Nothing);
    carry_out(dialog, decision);
    relayout(dialog);
    if let Some(position) = reveal_to {
        scroll_to(position);
    }
}

pub fn admin_grant_target_matches(generation: u64, ask: &AdminAsk) -> bool {
    if !is_alive(generation) || ask.generation != generation {
        return false;
    }
    with_gui(|gui| {
        gui.selected.as_deref() == Some(ask.instance_id.as_str())
            && gui.selection_epoch == ask.selection_epoch
            && gui
                .snapshot
                .as_ref()
                .is_some_and(|shot| shot.revision == ask.revision)
            && saved_grant_target(gui.draft.as_ref(), &ask.instance_id, &ask.saved_target)
    })
    .unwrap_or(false)
}

pub fn delete_target_matches(generation: u64, ask: &AdminAsk) -> bool {
    if !is_alive(generation) || ask.generation != generation {
        return false;
    }
    with_gui(|gui| {
        gui.selected_listed().is_some_and(|listed| {
            gui.page == ACCESS_PAGE
                && gui.deletion_allowed(&listed.status.id)
                && gui.snapshot.as_ref().is_some_and(|shot| {
                    confirmation_matches(
                        ask,
                        &listed.status.id,
                        &listed.status.saved.vault_path,
                        shot.revision,
                        gui.selection_epoch,
                    )
                })
        })
    })
    .unwrap_or(false)
}

fn saved_grant_target(draft: Option<&Draft>, id: &str, target: &str) -> bool {
    draft.is_some_and(|draft| {
        draft.base().instance(id).is_some()
            && draft
                .get(id)
                .is_some_and(|instance| crate::settings::same_target(&instance.vault_path, target))
    })
}

fn set_selection(gui: &mut Gui, selected: Option<String>) -> bool {
    if gui.selected == selected {
        return false;
    }
    gui.selected = selected;
    gui.selection_epoch = gui.selection_epoch.saturating_add(1);
    true
}

fn confirmation_matches(ask: &AdminAsk, id: &str, target: &str, revision: u64, epoch: u64) -> bool {
    ask.instance_id == id
        && ask.saved_target == target
        && ask.revision == revision
        && ask.selection_epoch == epoch
}

fn grant_confirmation_text(
    lang: Lang,
    name: &str,
    target: &str,
    state: Option<&model::ApprovalView>,
) -> String {
    let mut message = fill(
        lang,
        Key::AdminConfirmGrant,
        &[("name", name), ("target", target)],
    );
    if let Some(model::ApprovalView::Known(report)) = state {
        let extra = match report.approval {
            crate::admin::Relation::ThisTarget => Some(Key::AdminConfirmRegrant),
            crate::admin::Relation::OtherTarget => Some(Key::AdminConfirmReplace),
            _ => None,
        };
        if let Some(extra) = extra {
            message.push(' ');
            message.push_str(&t(lang, extra));
        }
    }
    message
}

/// A save the dialog of `generation` asks for (Slice 2C-4): its draft as settings that passed the
/// rules (`next`), the file the draft was made from (`basis`), and whether the dialog closes once
/// it took (OK) or stays (Apply). `id` is unique in the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveAsk {
    pub generation: u64,
    pub id: u64,
    pub close_after: bool,
    pub basis: Disk,
    pub next: Settings,
}

/// The number of the next save asked for (never 0, never twice).
static NEXT_SAVE: AtomicU64 = AtomicU64::new(1);
/// The file picker of the target (Slice 2C-4) is open now, and how many were opened (self-test).
static PICKER_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PICKERS: AtomicU64 = AtomicU64::new(0);
/// Browse requests refused (one already open, the dialog closing, nothing editable): self-test.
static BROWSE_REFUSED: AtomicU64 = AtomicU64::new(0);

pub fn browse_refused() -> u64 {
    BROWSE_REFUSED.load(Ordering::SeqCst)
}

/// What the last picker's result became (self-test): `PICKED_*`.
static PICKED: AtomicU8 = AtomicU8::new(PICKED_NONE);
/// The dialog was to go while the picker was open: it goes once the picker returned.
static DESTROY_AFTER_PICKER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// The quit's last step was reached while the picker was open: the tray's own window, destroyed
/// once the picker returned (0: none).
static OWNER_AFTER_PICKER: AtomicUsize = AtomicUsize::new(0);
pub const PICKED_NONE: u8 = 0;
/// A file was chosen and put in the draft.
pub const PICKED_TAKEN: u8 = 1;
/// The picker was cancelled: the draft is as it was.
pub const PICKED_CANCELLED: u8 = 2;
/// The dialog went (or another took its place) while the picker was open: the result is not used.
pub const PICKED_STALE: u8 = 3;

/// The save the dialog of `generation` asked for, taken (once). A save of another generation is
/// dropped: never handed on for this one.
pub fn take_save(generation: u64) -> Option<SaveAsk> {
    SAVE_ASK.with(|ask| {
        let taken = ask.borrow_mut().take()?;
        (taken.generation == generation).then_some(taken)
    })
}

/// Whether the target's file picker is open now (self-test).
pub fn picker_open() -> bool {
    PICKER_OPEN.load(Ordering::SeqCst)
}

/// How many pickers were opened, and what the last one's result became (self-test).
pub fn pickers() -> (u64, u8) {
    (
        PICKERS.load(Ordering::SeqCst),
        PICKED.load(Ordering::SeqCst),
    )
}

/// What the self-test reads of the dialog's draft from its own thread: whether it differs from
/// what is saved and its instances as typed (`None`: no draft), and whether a save's result is
/// awaited. Written by the dialog's thread after each change (`publish_probe`).
static DRAFT_PROBE: std::sync::Mutex<Option<(bool, Vec<DraftInstance>)>> =
    std::sync::Mutex::new(None);
static SAVING_PROBE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The dialog's draft now (self-test).
pub fn draft_now() -> Option<(bool, Vec<DraftInstance>)> {
    DRAFT_PROBE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Whether the dialog waits for the result of a save (self-test).
pub fn saving_now() -> bool {
    SAVING_PROBE.load(Ordering::SeqCst)
}

fn publish_probe(gui: &Gui) {
    *DRAFT_PROBE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = gui
        .draft
        .as_ref()
        .map(|draft| (draft.dirty(), draft.instances().to_vec()));
    SAVING_PROBE.store(gui.saving.is_some(), Ordering::SeqCst);
}

/// The dialog's window now, or null.
pub fn current() -> HWND {
    CURRENT.load(Ordering::SeqCst) as HWND
}

/// Whether the window of `generation` exists.
pub fn is_alive(generation: u64) -> bool {
    !current().is_null() && CURRENT_GENERATION.load(Ordering::SeqCst) == generation
}

/// The generation of the dialog's window now, if one exists.
pub fn current_generation() -> Option<u64> {
    (!current().is_null()).then(|| CURRENT_GENERATION.load(Ordering::SeqCst))
}

/// What the window of `generation` really is now.
pub fn seen(generation: u64) -> DialogSeen {
    classify(
        generation,
        is_alive(generation),
        ATTEMPT_GENERATION.load(Ordering::SeqCst),
        ATTEMPT.load(Ordering::SeqCst),
    )
}

/// Whether a creation is running now (the UI then decides nothing about the dialog).
pub fn creating() -> bool {
    ATTEMPT.load(Ordering::SeqCst) == ATTEMPT_RUNNING
}

/// `seen`, from what is recorded: whether the window of `generation` exists, and the last attempt.
fn classify(generation: u64, alive: bool, attempt_generation: u64, attempt: u8) -> DialogSeen {
    if alive {
        return DialogSeen::Alive;
    }
    if attempt_generation != generation {
        return DialogSeen::NotRun;
    }
    match attempt {
        ATTEMPT_RUNNING => DialogSeen::Running,
        ATTEMPT_FAILED => DialogSeen::Failed,
        // Made, and not alive: it was destroyed (whether or not its WM_NCDESTROY said so).
        ATTEMPT_MADE | ATTEMPT_DESTROYED => DialogSeen::Gone,
        _ => DialogSeen::NotRun,
    }
}

/// Whether a `WM_COMMAND` closes the dialog: Close clicked (`BN_CLICKED`; Esc arrives as that
/// through `IsDialogMessageW`). Enter (`IDOK`, there is no such button) and any other notification
/// (focus, double click, ...) do not.
pub fn is_close_command(wparam: WPARAM) -> bool {
    let (id, code) = (wparam & 0xFFFF, (wparam >> 16) & 0xFFFF);
    id == IDCANCEL && code == BN_CLICKED
}

pub fn windows_made() -> u64 {
    MADE.load(Ordering::SeqCst)
}

pub fn windows_alive() -> u64 {
    ALIVE.load(Ordering::SeqCst)
}

pub fn windows_peak() -> u64 {
    PEAK.load(Ordering::SeqCst)
}

/// Fonts made for a dialog window and not deleted yet.
pub fn fonts_owned() -> i64 {
    FONTS_OWNED.load(Ordering::SeqCst)
}

/// How many snapshots were put on a dialog window so far.
pub fn updates() -> u64 {
    UPDATES.load(Ordering::SeqCst)
}

/// The control the dialog shown last put the focus on (self-test).
pub fn first_focus() -> HWND {
    FIRST_FOCUS.load(Ordering::SeqCst) as HWND
}

/// The DPI the dialog's window is laid out for now (0: none yet).
pub fn laid_out_dpi() -> u32 {
    LAID_OUT_DPI.load(Ordering::SeqCst)
}

/// The Access page's rows, for the confirmation's fit (R2-01): the page, its actions row (whose
/// label is the execute button while confirming) and its confirmation note.
const ACCESS_PAGE: usize = 1;
const ADMIN_ACTIONS_ROW: usize = 1;
const ADMIN_NOTE_ROW: usize = 2;

/// Self-test only (R2-01): pixels of the Access page area the confirmation may not use, a stand-in
/// for a note longer than the window shows (the layout itself is unchanged); and the room the
/// Access page had at the last layout (its page area's height less its rows' height).
static CONFIRM_RESERVE: AtomicI32 = AtomicI32::new(0);
static CONFIRM_ROOM: AtomicI32 = AtomicI32::new(0);
/// Self-test probes (R2-05): page turns and tab-control page changes refused while an
/// administration operation is locked, and done, counted where the product's handlers decide
/// (on the dialog's own thread: `GUI` is that thread's).
static PAGE_TURNS_REFUSED: AtomicU64 = AtomicU64::new(0);
static PAGE_CHANGES_REFUSED: AtomicU64 = AtomicU64::new(0);
static PAGE_CHANGES_DONE: AtomicU64 = AtomicU64::new(0);
/// UAT-06-B2 (self-test probe): repaints of the tab control asked for after a confirmation was
/// shown or left, or its pages' controls moved with the tab control in place. Counts the request,
/// never that the screen is right.
static PAGE_REPAINTS: AtomicU64 = AtomicU64::new(0);
/// UAT-11-B3 (self-test probe): repaints of the whole window, every control and its frame
/// included, asked for after a DPI change (`change_dpi`). Counts the request, never that the
/// screen is right.
static DPI_REPAINTS: AtomicU64 = AtomicU64::new(0);
/// UAT-11-B3 (self-test probe): repaints of the instance list's own frame asked for after it was
/// enabled or disabled (`run`; UAT11-05: the list's alone, another control's are not counted).
/// Counts the request, never that the screen is right.
static LIST_FRAME_REPAINTS: AtomicU64 = AtomicU64::new(0);
/// UAT-11-B2 (self-test probe): scrolls of the page shown carried out (`scroll_to`).
static SCROLLS: AtomicU64 = AtomicU64::new(0);

/// UAT-11-B2: posted to the dialog itself after a key in it (`page_key`): the control the key
/// gave the focus to is scrolled into view (`reveal_focus`).
const WM_REVEAL_FOCUS: u32 = WM_APP + 31;
/// UAT-11-B1: posted to the dialog itself when a page's texts changed (`run`): they are measured
/// and laid out again (`relayout`), once for any number of changes.
const WM_RELAYOUT: u32 = WM_APP + 32;

thread_local! {
    /// A `WM_RELAYOUT` is posted and not yet handled (a layout in between does its work).
    static RELAYOUT_POSTED: Cell<bool> = const { Cell::new(false) };
}

/// The page area's scroll as the last layout or scroll left it: position, the height it shows,
/// the height of the page's content (self-test; written on the dialog's thread, read by the
/// self-test's). A position of -1: no layout yet.
static PAGE_SCROLL: [AtomicI32; 3] = [AtomicI32::new(-1), AtomicI32::new(0), AtomicI32::new(0)];

fn publish_scroll(position: i32, view: i32, content: i32) {
    for (slot, value) in PAGE_SCROLL.iter().zip([position, view, content]) {
        slot.store(value, Ordering::SeqCst);
    }
}

/// The page area's scroll now, as (position, the height it shows, the height of the page's
/// content), from the last layout or scroll (self-test).
pub fn page_scroll() -> Option<(i32, i32, i32)> {
    let [position, view, content] = [0, 1, 2].map(|at| PAGE_SCROLL[at].load(Ordering::SeqCst));
    (position >= 0 && !current().is_null()).then_some((position, view, content))
}

/// The scrolls of the page shown carried out so far (self-test).
pub fn scrolls() -> u64 {
    SCROLLS.load(Ordering::SeqCst)
}

/// The whole window's repaints asked for after a DPI change so far (self-test).
pub fn dpi_repaints() -> u64 {
    DPI_REPAINTS.load(Ordering::SeqCst)
}

/// The frame repaints of the instance list asked for so far, after it was enabled or disabled
/// (self-test).
pub fn list_frame_repaints() -> u64 {
    LIST_FRAME_REPAINTS.load(Ordering::SeqCst)
}

/// The tab control's repaints asked for so far (self-test).
pub fn page_repaints() -> u64 {
    PAGE_REPAINTS.load(Ordering::SeqCst)
}

/// Self-test (R2-01): reserves `px` of the Access page area from the next layout on. Nothing
/// outside a self-test run.
pub fn reserve_confirm_room(px: i32) {
    if fault::enabled() {
        CONFIRM_RESERVE.store(px.max(0), Ordering::SeqCst);
    }
}

/// The Access page's room at the last layout (self-test).
pub fn confirm_room() -> i32 {
    CONFIRM_ROOM.load(Ordering::SeqCst)
}

/// (page turns refused, page changes refused, page changes done) so far (self-test).
pub fn page_probes() -> (u64, u64, u64) {
    (
        PAGE_TURNS_REFUSED.load(Ordering::SeqCst),
        PAGE_CHANGES_REFUSED.load(Ordering::SeqCst),
        PAGE_CHANGES_DONE.load(Ordering::SeqCst),
    )
}

/// Self-test: whether this thread runs Per-Monitor V2 DPI aware (the manifest took effect); `None`
/// where Windows cannot say (before Windows 10 1607).
pub fn per_monitor_v2() -> Option<bool> {
    api::per_monitor_v2()
}

/// Self-test: the major version of the common controls this process uses (6 with the manifest).
pub fn common_controls_major() -> Option<u32> {
    #[repr(C)]
    struct DllVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
    }
    let name: Vec<u16> = "comctl32.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a module of this process (loaded with the controls), and the documented signature of
    // its DllGetVersion, given a DLLVERSIONINFO of its size.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let found = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            module,
            c"DllGetVersion".as_ptr() as *const u8,
        )?;
        let call: unsafe extern "system" fn(*mut DllVersionInfo) -> i32 =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(found);
        let mut info = DllVersionInfo {
            size: std::mem::size_of::<DllVersionInfo>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
        };
        (call(&mut info) >= 0).then_some(info.major)
    }
}

/// Self-test: the GDI objects this process holds now.
pub fn gdi_objects() -> u32 {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS,
    };
    // SAFETY: a count about our own process.
    unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
}

/// A control of the dialog now, by its id (`ids`), or null (self-test).
pub fn control(id: i32) -> HWND {
    let dialog = current();
    if dialog.is_null() {
        return dialog;
    }
    // SAFETY: looks up a child of our own dialog (or of its tab control, or of its page area) by
    // id; changes nothing.
    unsafe {
        let direct = GetDlgItem(dialog, id);
        if !direct.is_null() {
            return direct;
        }
        let tab = GetDlgItem(dialog, ids::TAB);
        let in_tab = GetDlgItem(tab, id);
        if !in_tab.is_null() {
            return in_tab;
        }
        GetDlgItem(GetDlgItem(tab, ids::PAGES), id)
    }
}

/// The UI's latest snapshot for the dialog of `generation`. Returns its number when it is new, or
/// `None` when it is the one offered already (then nothing needs to be told). Called by the UI
/// under its borrow: it only stores the snapshot.
pub fn offer(generation: u64, snapshot: DialogSnapshot) -> Option<u64> {
    CLOSING.store(false, Ordering::SeqCst);
    OFFER.with(|offer| {
        let mut offer = offer.borrow_mut();
        if let Some(current) = offer.as_ref() {
            if current.generation == generation && *current.snapshot == snapshot {
                return None;
            }
        }
        let version = OFFERS.with(|count| {
            count.set(count.get() + 1);
            count.get()
        });
        *offer = Some(Offer {
            generation,
            version,
            snapshot: Rc::new(snapshot),
        });
        Some(version)
    })
}

/// Nothing is offered any more (the dialog is closing or closed): a notice that comes late finds
/// nothing to put on a window.
pub fn withdraw() {
    clear_connect();
    CLOSING.store(true, Ordering::SeqCst);
    OFFER.with(|offer| *offer.borrow_mut() = None);
}

/// Nothing is offered (the dialog closes, the tray quits, or none is shown): no file picker is
/// opened, and the result of one that returns is not used (review round 1, S2C4-01 and -11).
static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// How often a dialog window or the tray's own window was destroyed while the file picker was
/// open (review round 1, P1): never, by contract. Counted where the destruction is seen
/// (`WM_DESTROY`), for the self-test's log.
static DESTROYED_DURING_PICKER: AtomicU64 = AtomicU64::new(0);

/// A window is being destroyed (its `WM_DESTROY`): counted if the picker is open now.
pub fn note_destroy() {
    if PICKER_OPEN.load(Ordering::SeqCst) {
        DESTROYED_DURING_PICKER.fetch_add(1, Ordering::SeqCst);
    }
}

pub fn destroyed_during_picker() -> u64 {
    DESTROYED_DURING_PICKER.load(Ordering::SeqCst)
}

/// The file picker is open, owned by the code that opened it: only one at a time (an atomic
/// swap), and only that code ends it (dropped on every way out, review round 1, S2C4-01).
struct PickerOpen;

impl PickerOpen {
    fn take() -> Option<Self> {
        PICKER_OPEN
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| PickerOpen)
    }
}

impl Drop for PickerOpen {
    fn drop(&mut self) {
        PICKER_OPEN.store(false, Ordering::SeqCst);
    }
}

/// Puts the latest offer on the window of `generation`, if that window exists, the offer is for it
/// and newer than what it shows. Outside the UI's borrow (it changes controls).
pub fn sync(generation: u64) {
    if !is_alive(generation) {
        return;
    }
    let latest = OFFER.with(|offer| for_generation(offer.borrow().as_ref(), generation));
    if let Some((version, snapshot)) = latest {
        apply_snapshot(snapshot, version);
    }
}

/// The offer for the window of `generation`: none if the offer is for another one.
fn for_generation(offer: Option<&Offer>, generation: u64) -> Option<(u64, Rc<DialogSnapshot>)> {
    offer
        .filter(|offer| offer.generation == generation)
        .map(|offer| (offer.version, Rc::clone(&offer.snapshot)))
}

/// `sync` for whatever dialog exists (the UI's watch timer: a lost notice is made up for).
pub fn sync_current() {
    if let Some(generation) = current_generation() {
        sync(generation);
    }
}

/// Makes and shows the dialog of `generation`, owned by `owner`. False when it could not be made,
/// or when a dialog window exists already (never two).
///
/// # Safety
/// `owner` is a window of the calling thread that outlives the dialog (the tray's hidden window,
/// which destroys the dialog before itself), and the caller holds no borrow the dialog procedure
/// could need (it needs none: see the module notes).
pub unsafe fn create(owner: HWND, generation: u64, lang: Lang) -> bool {
    if generation == 0 {
        return false;
    }
    // Recorded before anything else, so that a lost report never hides what became of it.
    ATTEMPT_GENERATION.store(generation, Ordering::SeqCst);
    ATTEMPT.store(ATTEMPT_RUNNING, Ordering::SeqCst);
    if !current().is_null() || fault::take(Fault::CreateWindowFail) {
        ATTEMPT.store(ATTEMPT_FAILED, Ordering::SeqCst);
        return false;
    }
    OWNER.store(owner as usize, Ordering::SeqCst);
    let words = template(&t(lang, Key::DialogTitle));
    // A DWORD-aligned copy: the template's items are aligned relative to its start.
    let mut aligned = vec![0u32; words.len().div_ceil(2)];
    for (at, word) in words.iter().enumerate() {
        let shift = if at % 2 == 0 { 0 } else { 16 };
        aligned[at / 2] |= u32::from(*word) << shift;
    }
    MAKING.with(|making| making.set(Some(lang)));
    // SAFETY: a complete template in memory that lives for the call (Windows copies it); the
    // procedure below borrows nothing of the UI; the owner is the tray's own window on this thread.
    let dialog = unsafe {
        CreateDialogIndirectParamW(
            GetModuleHandleW(std::ptr::null()),
            aligned.as_ptr() as *const DLGTEMPLATE,
            owner,
            Some(dialog_proc),
            generation as LPARAM,
        )
    };
    MAKING.with(|making| making.set(None));
    // A window destroyed inside its own creation (its controls could not be made) stays recorded
    // as destroyed, and was not made.
    let outcome = if dialog.is_null() {
        ATTEMPT_FAILED
    } else {
        ATTEMPT_MADE
    };
    let _ = ATTEMPT.compare_exchange(ATTEMPT_RUNNING, outcome, Ordering::SeqCst, Ordering::SeqCst);
    if dialog.is_null() || !is_alive(generation) {
        return false;
    }
    show(dialog);
    true
}

/// Destroys the dialog of `generation` if it exists. Its `WM_NCDESTROY` reports the end; whether
/// it is gone is `!is_alive(generation)` afterwards, whatever this returned.
///
/// Slice 2C-4: while the target's file picker is open (its own modal loop runs on this thread,
/// owned by the dialog), the dialog is not destroyed under it: the picker is asked to close, and
/// the dialog is destroyed as soon as the picker has returned (`on_browse`). False then.
pub fn destroy(generation: u64) -> bool {
    if !is_alive(generation) || fault::take(Fault::DestroyWindowFail) {
        return false;
    }
    if close_picker() {
        return false;
    }
    // SAFETY: our own dialog, on the thread that made it; its procedure borrows nothing of the UI.
    unsafe { DestroyWindow(current()) != 0 }
}

/// Destroys whatever dialog exists (the quit's last step, before the owner goes). While the file
/// picker is open, as `destroy`: after it returned.
pub fn destroy_current() -> bool {
    let dialog = current();
    if dialog.is_null() || close_picker() {
        return false;
    }
    // SAFETY: as in `destroy`.
    unsafe { DestroyWindow(dialog) != 0 }
}

/// The dialog is to go while the file picker is open: the picker is asked to close (its Cancel,
/// posted: it closes in its own loop, never destroyed from outside it), and the dialog goes once it
/// returned. True when a picker was open.
fn close_picker() -> bool {
    if !PICKER_OPEN.load(Ordering::SeqCst) {
        return false;
    }
    DESTROY_AFTER_PICKER.store(true, Ordering::SeqCst);
    ask_picker_to_close();
    true
}

/// While a picker is open and the dialog is to go: its Cancel is asked again (review round 1,
/// S2C4-10b: its window may not have existed at the first request). Called by the UI's timer;
/// false when no picker is open any more.
pub fn retry_close_picker() -> bool {
    if !PICKER_OPEN.load(Ordering::SeqCst) {
        return false;
    }
    if DESTROY_AFTER_PICKER.load(Ordering::SeqCst) {
        ask_picker_to_close();
    }
    true
}

/// Posts Cancel to the open picker's windows, the boxes it shows over itself first (a file not
/// found, ...: the picker takes no command while one is up), then the picker. Never a window of
/// another thread or process, never one that is not the picker or owned (directly or not) by it,
/// never destroyed from here.
fn ask_picker_to_close() {
    if fault::take(Fault::PickerCloseLost) {
        return;
    }
    let windows = picker_windows(current());
    // SAFETY: Cancel posted to dialog windows of this thread that belong to the picker; never
    // waits.
    unsafe {
        for window in windows {
            PostMessageW(window, WM_COMMAND, IDCANCEL, 0);
        }
    }
}

/// The dialog windows (`#32770`) of this thread.
fn thread_dialogs() -> Vec<HWND> {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumThreadWindows;
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> i32 {
        // SAFETY: `found` is the vector `thread_dialogs` passed, alive for the call.
        unsafe { (*(found as *mut Vec<HWND>)).push(hwnd) };
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: enumerates this thread's top-level windows into a vector of ours; questions only.
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(each),
            &mut all as *mut Vec<HWND> as LPARAM,
        )
    };
    all.into_iter()
        .filter(|hwnd| is_dialog_class(*hwnd))
        .collect()
}

fn is_dialog_class(hwnd: HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buffer = [0u16; 16];
    // SAFETY: a question about a window of this thread; the buffer is ours.
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize]) == "#32770"
}

fn owner_of(hwnd: HWND) -> HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindow, GW_OWNER};
    // SAFETY: a question about a window.
    unsafe { GetWindow(hwnd, GW_OWNER) }
}

/// The picker of the settings dialog `dialog` (a dialog window of this thread it owns), and every
/// dialog window of this thread whose owner chain reaches the picker: those first, the deepest
/// first, the picker last. Empty when there is none (yet).
fn picker_windows(dialog: HWND) -> Vec<HWND> {
    if dialog.is_null() {
        return Vec::new();
    }
    let all = thread_dialogs();
    let Some(picker) = all.iter().copied().find(|hwnd| owner_of(*hwnd) == dialog) else {
        return Vec::new();
    };
    let depth = |hwnd: HWND| {
        let mut at = owner_of(hwnd);
        for level in 1..=8 {
            if at.is_null() {
                return None;
            }
            if at == picker {
                return Some(level);
            }
            at = owner_of(at);
        }
        None
    };
    let mut over: Vec<(usize, HWND)> = all
        .iter()
        .copied()
        .filter(|hwnd| *hwnd != picker)
        .filter_map(|hwnd| depth(hwnd).map(|level| (level, hwnd)))
        .collect();
    over.sort_by_key(|(level, _)| std::cmp::Reverse(*level));
    let mut windows: Vec<HWND> = over.into_iter().map(|(_, hwnd)| hwnd).collect();
    windows.push(picker);
    windows
}

/// The quit's last step found the file picker open (`ui::Ui::finish_now`): the tray's own window
/// (`owner`, the dialog's owner) is destroyed once the picker has returned and the dialog went,
/// never under the picker's loop. False when no picker is open (then the caller destroys it now).
pub fn destroy_owner_after_picker(owner: HWND) -> bool {
    if !close_picker() {
        return false;
    }
    OWNER_AFTER_PICKER.store(owner as usize, Ordering::SeqCst);
    true
}

/// Brings the dialog of `generation` to the front (a click on its menu item while it is shown).
pub fn front(generation: u64) -> bool {
    if !is_alive(generation) {
        return false;
    }
    let dialog = current();
    // SAFETY: our own dialog.
    unsafe {
        ShowWindow(dialog, SW_SHOWNORMAL);
        SetForegroundWindow(dialog) != 0
    }
}

/// The generation of the dialog window `dialog` (0 for a window that never got it).
fn generation_of(dialog: HWND) -> u64 {
    // SAFETY: reads the generation stored at WM_INITDIALOG.
    unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) as u64 }
}

/// Posts an event of the dialog to the UI. False when it could not be posted.
fn post(dialog: HWND, event: isize) -> bool {
    let generation = generation_of(dialog);
    let owner = OWNER.load(Ordering::SeqCst) as HWND;
    if event == EVENT_DESTROYED && fault::take(Fault::DestroyedEventLost) {
        return true;
    }
    // SAFETY: a posted message to the tray's own window; never waits.
    generation != 0
        && !owner.is_null()
        && unsafe { PostMessageW(owner, WM_DIALOG_EVENT, generation as WPARAM, event) } != 0
}

fn post_selection_changed() {
    if !fault::take(Fault::SelectionEventLost) {
        post(current(), EVENT_SELECTION);
    }
}

/// The generation whose save waits to be taken by the UI (its notice may have been lost: the UI's
/// watch timer looks here too).
pub fn save_waiting() -> Option<u64> {
    SAVE_ASK.with(|ask| ask.borrow().as_ref().map(|ask| ask.generation))
}

/// The dialog procedure. Called by Windows inside `CreateDialogIndirectParamW`, `DestroyWindow`,
/// `IsDialogMessageW`, `DispatchMessageW` and the control calls of this module: it reads and writes
/// the atomics and the `GUI` state of this module (never across a call that comes back here) and
/// posts to the owner.
unsafe extern "system" fn dialog_proc(
    dialog: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match msg {
        WM_INITDIALOG => {
            // SAFETY: our own window; the generation is the creation's parameter.
            unsafe { SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam) };
            CURRENT_GENERATION.store(lparam as u64, Ordering::SeqCst);
            CURRENT.store(dialog as usize, Ordering::SeqCst);
            MADE.fetch_add(1, Ordering::SeqCst);
            let alive = ALIVE.fetch_add(1, Ordering::SeqCst) + 1;
            PEAK.fetch_max(alive, Ordering::SeqCst);
            // The product icon (resource 1, embedded by build.rs); none in a build without it.
            // SAFETY: a shared icon of this executable; nothing to free.
            unsafe {
                let icon = LoadIconW(GetModuleHandleW(std::ptr::null()), 1 as _);
                if !icon.is_null() {
                    SendMessageW(dialog, WM_SETICON, 0, icon as LPARAM);
                    SendMessageW(dialog, WM_SETICON, 1, icon as LPARAM);
                }
            }
            let lang = MAKING.with(Cell::get).unwrap_or(Lang::En);
            if build(dialog, lang).is_err() {
                // A control could not be made: the window goes again at once (its font is freed
                // at its WM_NCDESTROY); its creation counts as failed.
                // SAFETY: our own window, inside its creation, on its thread.
                unsafe { DestroyWindow(dialog) };
                return 0;
            }
            sync(lparam as u64);
            0 // the focus is set once the window is shown (`show`)
        }
        WM_COMMAND => {
            // The pages' controls are the tab control's children: their notifications reach here
            // through its subclass (`tab_proc`). None is acted on while the window goes.
            if DYING.with(Cell::get) {
                return 0;
            }
            let (id, code) = ((wparam & 0xFFFF) as i32, (wparam >> 16) & 0xFFFF);
            if is_close_command(wparam) {
                // Cancel, and Esc (`IsDialogMessageW` sends it as IDCANCEL).
                on_cancel(dialog);
                return 1;
            }
            match (id, code) {
                (ids::OK, BN_CLICKED) => on_save(dialog, true),
                (ids::APPLY, BN_CLICKED) => on_save(dialog, false),
                (ids::ADD, BN_CLICKED) => on_add(),
                (ids::DISCARD, BN_CLICKED) => on_discard(),
                (ids::RECOVER, BN_CLICKED) => {
                    capture_orphan_recovery(dialog);
                }
                (id, BN_CLICKED) if (ids::page(1, 1, 0)..=ids::page(1, 1, 2)).contains(&id) => {
                    on_admin_button(dialog, (id - ids::page(1, 1, 0)) as usize)
                }
                (id, BN_CLICKED) if id == ids::page(1, 1, 4) => on_admin_button(dialog, 3),
                (id, BN_CLICKED) if id == ids::page(CONNECT_PAGE, CONNECT_ACTIONS, 0) => {
                    on_connect_button(dialog, ConnectAction::Endpoint)
                }
                (id, BN_CLICKED) if id == ids::page(CONNECT_PAGE, CONNECT_ACTIONS, 1) => {
                    on_connect_button(dialog, ConnectAction::Show)
                }
                (id, BN_CLICKED) if id == ids::page(CONNECT_PAGE, CONNECT_ACTIONS, 2) => {
                    on_connect_button(dialog, ConnectAction::Copy)
                }
                (id, BN_CLICKED) if id == ids::page(CONNECT_PAGE, CONNECT_ACTIONS, 4) => {
                    on_regeneration_button(dialog, false)
                }
                (id, BN_CLICKED) if is_browse(id) => on_browse(dialog),
                (_, EN_CHANGE | BN_CLICKED) if lparam != 0 => on_field_changed(lparam as HWND),
                // Enter (`IDOK`: no button has that id) and anything else: nothing.
                _ => return 0,
            }
            1
        }
        WM_CLOSE => {
            // The window's close button: as Cancel.
            on_cancel(dialog);
            1
        }
        WM_SIZE => {
            relayout(dialog);
            1
        }
        WM_RELAYOUT => {
            if RELAYOUT_POSTED.with(Cell::get) && !DYING.with(Cell::get) {
                relayout(dialog);
            }
            1
        }
        WM_REVEAL_FOCUS => {
            if !DYING.with(Cell::get) {
                reveal_focus();
            }
            1
        }
        WM_GETMINMAXINFO => {
            let Some(dpi) = with_gui(|gui| gui.dpi) else {
                return 0;
            };
            // The minimum at the window's DPI now, never more than its monitor's work area (review
            // round 1, S2C3-06): a minimum larger than the screen would push Close out of reach.
            let wanted = window_size(dpi, layout::min_client(dpi));
            let (width, height) = layout::min_track(wanted, work_area(dialog));
            if lparam == 0 {
                return 0;
            }
            // SAFETY: Windows passes a MINMAXINFO it owns for the call (checked not null).
            unsafe {
                let info = lparam as *mut MINMAXINFO;
                (*info).ptMinTrackSize = POINT {
                    x: width,
                    y: height,
                };
            }
            1
        }
        WM_DPICHANGED => {
            // The rectangle Windows suggests; none given (never expected): placed as at its start.
            let suggested = (lparam != 0).then(|| {
                // SAFETY: Windows passes the suggested window rectangle for the call (not null).
                unsafe { *(lparam as *const RECT) }
            });
            change_dpi(dialog, (wparam & 0xFFFF) as u32, suggested);
            1
        }
        WM_DESTROY => {
            clear_connect();
            // Never while its file picker is open (review round 1, P1): counted if it is.
            note_destroy();
            // Its controls go now (the list tells of every item it drops): nothing of it is acted
            // on any more (review round 1, S2C3-07).
            DYING.with(|dying| dying.set(true));
            0
        }
        WM_NOTIFY => {
            if DYING.with(Cell::get) || lparam == 0 {
                return 0;
            }
            // SAFETY: Windows passes an NMHDR (the head of the notification) for the call.
            let header = unsafe { &*(lparam as *const NMHDR) };
            match header.code {
                LVN_ITEMCHANGED if header.idFrom == ids::LIST as usize => {
                    // SAFETY: an LVN_ITEMCHANGED carries an NMLISTVIEW.
                    let change = unsafe { &*(lparam as *const NMLISTVIEW) };
                    const LVIF_STATE: u32 = 0x8;
                    const LVIS_SELECTED: u32 = 0x2;
                    let selection = change.uChanged & LVIF_STATE != 0
                        && (change.uNewState ^ change.uOldState) & LVIS_SELECTED != 0;
                    if selection && !OURS.with(Cell::get) {
                        on_user_selection();
                    }
                }
                // UAT-06-B2: the tab control stays enabled (its pages' controls are its
                // children: a disabled parent takes the mouse from an enabled confirmation
                // button); a page change asked for while an administration operation is locked
                // is refused here, before the tab control moves its selection.
                TCN_SELCHANGING if header.idFrom == ids::TAB as usize => {
                    if page_change_refused() {
                        // SAFETY: our own dialog; DLGPROC's result of a notification goes there.
                        unsafe { SetWindowLongPtrW(dialog, DWLP_MSGRESULT as i32, 1) };
                        return 1;
                    }
                }
                TCN_SELCHANGE if header.idFrom == ids::TAB as usize => on_page_change(),
                _ => {}
            }
            0
        }
        WM_NCDESTROY => {
            // SAFETY: still readable during WM_NCDESTROY.
            let generation = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as u64;
            // Its controls are gone already (destroyed before it): its font is used by nothing.
            let gui = GUI.with(|gui| {
                gui.try_borrow_mut().ok().and_then(|mut gui| {
                    if gui.as_ref().is_some_and(|gui| gui.dialog == dialog) {
                        gui.take()
                    } else {
                        None
                    }
                })
            });
            if let Some(gui) = gui {
                free_font(gui.font);
                LAID_OUT_DPI.store(0, Ordering::SeqCst);
            }
            // Its draft goes with it (never saved by its going), and a save it asked for that the
            // UI did not take is not handed on any more.
            SAVE_ASK.with(|ask| ask.borrow_mut().take());
            if generation != 0 {
                clear_admin_ask(generation);
                clear_orphan_recovery(generation);
            }
            *DRAFT_PROBE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            SAVING_PROBE.store(false, Ordering::SeqCst);
            DYING.with(|dying| dying.set(false));
            if generation != 0 {
                if ATTEMPT_GENERATION.load(Ordering::SeqCst) == generation {
                    ATTEMPT.store(ATTEMPT_DESTROYED, Ordering::SeqCst);
                }
                ALIVE.fetch_sub(1, Ordering::SeqCst);
                let _ = CURRENT.compare_exchange(
                    dialog as usize,
                    0,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                post(dialog, EVENT_DESTROYED);
            }
            0
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// The window's contents.

/// A font the window uses: made here (and then deleted here), or the stock one (never deleted).
struct Font {
    handle: HFONT,
    owned: bool,
}

/// One row of a page: its label (or note) and its values; null where it has none.
struct PageRow {
    label: HWND,
    values: [HWND; 2],
    /// Whether its values are values (not the header's column titles).
    holds_values: bool,
    /// A two-value row's name for its second value ("<field> (applied to the running server)"),
    /// a static of no size just before that edit: screen readers name an edit by the static before
    /// it (review round 1, S2C3-07). Null for other rows.
    second_name: HWND,
    /// The field its first value edits (Slice 2C-4): that control is the draft's.
    edit: Option<Field>,
    /// Its push button (the target's Browse), or null.
    button: HWND,
}

/// The dialog's save that waits for its result: its id, whether the dialog closes once it took,
/// and whether it changes the target of a saved instance (said with its result).
#[derive(Debug, Clone, Default)]
struct Saving {
    /// The saved instances whose target this save changes (whether one is held is read from the
    /// manager's state when the result comes).
    targets: Vec<String>,
}

/// What a click on a button decided, carried out after the state's borrow.
enum Decision {
    Nothing,
    /// Change the window (`Plan`), and maybe ask the UI for something.
    Plan(Box<Plan>, Option<isize>),
    /// Ask the UI to close the dialog.
    Close,
}

struct Gui {
    dialog: HWND,
    lang: Lang,
    dpi: u32,
    line_px: i32,
    font: Font,
    list_label: HWND,
    list: HWND,
    add: HWND,
    discard: HWND,
    recover: HWND,
    tab: HWND,
    notice: HWND,
    status: HWND,
    ok: HWND,
    close: HWND,
    apply: HWND,
    empty: HWND,
    /// The rows of each page, in the order of `TABS`.
    pages: Vec<Vec<PageRow>>,
    /// The draft's controls and the field each edits (Slice 2C-4).
    editors: Vec<(HWND, Field)>,
    /// What each control shows now, whether it is visible, enabled and (a check box) checked: only
    /// a change is made (a value that stays the same keeps its selection, scroll position and
    /// caret). An editable control's entry is updated as it is typed in.
    texts: HashMap<usize, String>,
    visible: HashMap<usize, bool>,
    enabled: HashMap<usize, bool>,
    checks: HashMap<usize, bool>,
    /// The number of the snapshot shown, and the snapshot.
    version: u64,
    snapshot: Option<Rc<DialogSnapshot>>,
    /// The list as shown, and the selected instance: by its id; its row only to find a neighbour.
    rows: Vec<ListRow>,
    selected: Option<String>,
    selected_row: Option<usize>,
    selection_epoch: u64,
    page: usize,
    /// The draft (Slice 2C-4): made once the settings can be edited, kept whatever is shown,
    /// replaced only by a save of it that took (or, while it changes nothing, by the settings now
    /// in force). Never saved by closing, never applied by itself.
    draft: Option<Draft>,
    writable: Writable,
    /// This dialog's save that waits for its result: nothing else can be asked for meanwhile.
    saving: Option<Saving>,
    /// Which result settles what (`dialog_model::SaveTrack`, review round 1, S2C4-08).
    track: model::SaveTrack,
    /// A save whose result came as "not known", and the draft as it was then.
    unknown: Option<(Saving, Option<Draft>)>,
    /// A refusal, a result, or the warning before unsaved changes are thrown away.
    message: Option<String>,
    /// Cancel was asked once with unsaved changes: the next one closes.
    discard_armed: bool,
    confirm: Option<AdminAsk>,
    regeneration_context: Option<ConnectContext>,
    /// R2-01: the confirmation was measured to fit (whole page, execute button inside it) by the
    /// last layout, for the note text in `confirm_measured`. A new confirmation starts unmeasured
    /// (false, `None`); only `relayout` sets it, and only for the text it measured.
    confirm_fits: bool,
    confirm_measured: Option<String>,
    admin_requesting: bool,
    admin_requesting_change: bool,
    admin_ack_seen: u64,
    /// UAT-06-B2: whether the last layout was of a confirmation, and where it put the tab control
    /// and the pages' controls (by handle): a confirmation shown or left, or a page layout that
    /// changed with the tab control in the same place (not a resize), asks for the tab control to
    /// be painted again.
    laid_out_confirming: bool,
    placed_tab: Option<Rect>,
    placed: HashMap<usize, Rect>,
    /// UAT-11-B2: the page area (the pages' controls' parent, inside the tab control), how far the
    /// page shown is scrolled, the height the area shows and the height the page's content needs
    /// (both from the last layout), and what is left of the wheel's last turns.
    pages_host: HWND,
    scroll: i32,
    view_h: i32,
    content_h: i32,
    wheel_carry: i32,
    /// UAT-11-B2: what a confirmation must show at once (its action row to the bottom of its
    /// note), in the page's content coordinates, from the last layout; `None` when there is no
    /// confirmation (or it could not be laid out).
    confirm_span: Option<(i32, i32)>,
    /// The control a keyboard focus change was last revealed for (`reveal_focus`).
    revealed: usize,
    /// The page shown's controls where its content puts them (not scrolled), from the last layout:
    /// a scroll moves them by its position, without measuring again (`scroll_to`).
    shown_rects: Vec<(HWND, Rect)>,
    /// The content width each page was laid out for last (`relayout` measures it there first).
    page_widths: Vec<i32>,
}

/// The state of a check box.
const BST_CHECKED: usize = 1;

impl Gui {
    fn controls(&self) -> Vec<HWND> {
        let mut all = vec![
            self.list_label,
            self.list,
            self.add,
            self.discard,
            self.recover,
            self.tab,
            self.notice,
            self.status,
            self.ok,
            self.close,
            self.apply,
            self.empty,
        ];
        for row in self.pages.iter().flatten() {
            all.extend(
                std::iter::once(row.label)
                    .chain(row.values)
                    .chain([row.second_name, row.button])
                    .filter(|hwnd| !hwnd.is_null()),
            );
        }
        all
    }

    fn selected_listed(&self) -> Option<&InstanceSnapshot> {
        let id = self.selected.as_deref()?;
        self.snapshot
            .as_ref()?
            .instances
            .iter()
            .find(|instance| instance.status.id == id)
    }

    /// The selected instance in the draft.
    fn selected_drafted(&self) -> Option<&DraftInstance> {
        let id = self.selected.as_deref()?;
        self.draft.as_ref()?.get(id)
    }

    /// Whether an instance is selected whose details can be shown (listed by the manager, or
    /// added in the draft).
    fn has_selection(&self) -> bool {
        self.selected_listed().is_some() || self.selected_drafted().is_some()
    }

    /// The selected instance can be edited now: the draft has it, a save can be asked for, and
    /// none waits for its result.
    fn editable_now(&self) -> bool {
        self.writable == Writable::Yes
            && self.saving.is_none()
            && !self.admin_operation_locked()
            && self.selected_drafted().is_some()
    }

    fn admin_busy(&self) -> bool {
        self.admin_requesting_change
            || self.snapshot.as_ref().is_some_and(|shot| {
                shot.deleting
                    || (!shot.admin.controller_ended && shot.admin.busy && shot.admin.changing)
            })
    }

    fn admin_operation_locked(&self) -> bool {
        self.confirm.is_some() || self.admin_busy()
    }

    /// R2-01: a confirmation can be carried out now: there is one, the last layout measured it to
    /// fit, and what it measured is the note shown now (a note that changed since is unmeasured).
    fn confirm_ready(&self) -> bool {
        self.confirm.is_some()
            && self.confirm_fits
            && self.confirm_measured.as_deref() == Some(self.admin_confirmation_text().as_str())
    }

    /// UAT-11-B2: the confirmation's action row and its whole note are shown at once now (at the
    /// page's scroll, from the last layout). Not known is "not shown" (fail closed).
    fn confirm_in_view(&self) -> bool {
        self.confirm.is_some()
            && self
                .confirm_span
                .is_some_and(|(top, bottom)| layout::shows(self.scroll, self.view_h, top, bottom))
    }

    /// UAT11-02: the confirmation is shown on the screen now, as the window's own state tells, and
    /// not only at the page's scroll: the dialog is shown and not minimized; the tab control shows
    /// the confirmation's page (the page the dialog keeps, and the tab Windows has selected); the
    /// note and Execute and Back are shown (each with every ancestor: `IsWindowVisible`) and lie
    /// inside the page area; the note holds the confirmation's text, in the dialog's font, every
    /// line of it shown. Anything that cannot be asked or does not answer: not shown (fail
    /// closed). Windows of other applications above it are not looked at.
    fn confirm_shown_now(&self) -> bool {
        self.confirm_in_view() && self.confirm_on_screen()
    }

    /// The confirmation's page, note, Execute and Back.
    fn confirm_controls(&self) -> Option<(usize, HWND, HWND, HWND)> {
        if self.regeneration_context.is_some() {
            let rows = self.pages.get(CONNECT_PAGE)?;
            let actions = rows.get(CONNECT_ACTIONS)?;
            let note = rows.get(CONNECT_CONFIRM_NOTE)?.label;
            Some((CONNECT_PAGE, note, actions.button, actions.label))
        } else {
            let rows = self.pages.get(ACCESS_PAGE)?;
            let actions = rows.get(ADMIN_ACTIONS_ROW)?;
            let note = rows.get(ADMIN_NOTE_ROW)?.label;
            Some((ACCESS_PAGE, note, actions.label, actions.values[0]))
        }
    }

    fn confirm_on_screen(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, WM_GETFONT};
        let Some((page, note, execute, back)) = self.confirm_controls() else {
            return false;
        };
        let controls = [note, execute, back];
        if self.confirm.is_none()
            || self.page != page
            || self.tab.is_null()
            || self.pages_host.is_null()
            || controls.iter().any(|hwnd| hwnd.is_null())
        {
            return false;
        }
        // SAFETY: questions about our own windows; the rectangles are ours.
        unsafe {
            let dialog = GetAncestor(self.tab, GA_ROOT);
            if dialog.is_null()
                || IsWindowVisible(dialog) == 0
                || IsIconic(dialog) != 0
                || SendMessageW(self.tab, TCM_GETCURSEL, 0, 0) != page as isize
                || controls.iter().any(|hwnd| IsWindowVisible(*hwnd) == 0)
            {
                return false;
            }
            // The page area's client rectangle on the screen; each control's rectangle inside it.
            let mut area = RECT::default();
            if GetClientRect(self.pages_host, &mut area) == 0 || area.right <= 0 || area.bottom <= 0
            {
                return false;
            }
            let mut corners = [
                POINT { x: 0, y: 0 },
                POINT {
                    x: area.right,
                    y: area.bottom,
                },
            ];
            windows_sys::Win32::Foundation::SetLastError(0);
            if MapWindowPoints(
                self.pages_host,
                std::ptr::null_mut(),
                corners.as_mut_ptr(),
                2,
            ) == 0
                && windows_sys::Win32::Foundation::GetLastError() != 0
            {
                return false;
            }
            for hwnd in controls {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect) == 0
                    || rect.right <= rect.left
                    || rect.bottom <= rect.top
                    || rect.left < corners[0].x
                    || rect.top < corners[0].y
                    || rect.right > corners[1].x
                    || rect.bottom > corners[1].y
                {
                    return false;
                }
            }
            SendMessageW(note, WM_GETFONT, 0, 0) as HFONT == self.font.handle
                && window_text(note) == self.admin_confirmation_text()
                && shows_whole(note)
        }
    }

    /// The scroll that shows the confirmation's action row and whole note (`None` without one).
    fn confirm_reveal(&self) -> Option<i32> {
        let (top, bottom) = self.confirm_span?;
        Some(layout::reveal(
            self.scroll,
            self.view_h,
            top,
            bottom,
            self.content_h,
        ))
    }

    /// The request to scroll a confirmation into view is done with once it is carried out.
    fn clear_scroll_hint(&mut self) {
        if self.message.as_deref() == Some(t(self.lang, Key::AdminConfirmScroll).as_str()) {
            self.message = None;
        }
    }

    /// R2-06: `id` is an instance of the saved settings the dialog's snapshot was made from (one
    /// the manager still lists after it left the settings, e.g. while it stops, is not).
    fn saved_in_basis(&self, id: &str) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|shot| shot.edit.basis.as_ref())
            .is_some_and(|basis| basis.settings().instance(id).is_some())
    }

    fn deletion_allowed(&self, id: &str) -> bool {
        self.writable == Writable::Yes
            && self.saving.is_none()
            && self.snapshot.as_ref().is_some_and(|shot| {
                shot.deletions_available
                    && !shot.deleting
                    && !shot.admin.controller_ended
                    && shot.controller == model::ControllerHealth::Live
            })
            && self
                .draft
                .as_ref()
                .is_some_and(|draft| !draft.dirty() && !draft.is_new(id))
            && self.saved_in_basis(id)
    }

    fn regeneration_allowed(&self) -> bool {
        self.page == CONNECT_PAGE && !self.admin_busy() && self.saving.is_none()
            && self.writable == Writable::Yes
            && self.snapshot.as_ref().is_some_and(|snapshot| snapshot.controller == model::ControllerHealth::Live && !snapshot.admin.controller_ended && !snapshot.admin.busy)
            && self.draft.as_ref().is_some_and(|draft| !draft.dirty())
            && self.selected_listed().is_some_and(|selected| {
                self.saved_in_basis(&selected.status.id) && selected.status.deletion_block.is_none()
                    && selected.status.previous == crate::manager::Previous::Ended
                    && !matches!(selected.status.regeneration, Some(crate::manager::RegenerationStatus::Running | crate::manager::RegenerationStatus::AwaitingExit))
                    && selected.status.hold.is_none()
                    && matches!(selected.status.snapshot.state, crate::state::ServerState::Running | crate::state::ServerState::Stopped)
            })
            && self.admin_view().is_some_and(|view| matches!(&view.state,
                model::ApprovalView::Known(report) if report.approval == crate::admin::Relation::ThisTarget
                    && report.generation.is_some()))
    }

    fn admin_view(&self) -> Option<&model::AdminView> {
        let listed = self.selected_listed()?;
        let view = &self.snapshot.as_ref()?.admin;
        (view.instance_id.as_deref() == Some(listed.status.id.as_str())
            && view.target.as_deref() == Some(listed.status.saved.vault_path.as_str())
            && view.revision == self.snapshot.as_ref().map(|shot| shot.revision)
            && view.selection_epoch == Some(self.selection_epoch))
        .then_some(view)
    }

    fn admin_confirmation_text(&self) -> String {
        let Some(confirm) = &self.confirm else {
            return t(self.lang, Key::AdminHelp);
        };
        let name = self
            .selected_listed()
            .map_or("", |listed| listed.status.saved.name.as_str());
        match confirm.action {
            AdminAction::Approve => grant_confirmation_text(
                self.lang,
                name,
                &confirm.saved_target,
                self.admin_view().map(|view| &view.state),
            ),
            // UAT11-01: the saved vault the withdrawal is matched against (`confirmation_matches`,
            // and the selection the tray checks before it sends), shown in full like the others.
            AdminAction::Withdraw => fill(
                self.lang,
                Key::AdminConfirmRevoke,
                &[("name", name), ("target", &confirm.saved_target)],
            ),
            AdminAction::Delete => fill(
                self.lang,
                Key::DeleteConfirm,
                &[
                    ("name", name),
                    ("id", &confirm.instance_id),
                    ("target", &confirm.saved_target),
                ],
            ),
            AdminAction::Status => t(self.lang, Key::AdminHelp),
            AdminAction::Regenerate => fill(
                self.lang,
                Key::RegenerateConfirm,
                &[
                    ("name", name),
                    ("id", &confirm.instance_id),
                    ("target", &confirm.saved_target),
                ],
            ),
        }
    }

    fn notice_text(&self) -> String {
        if let Some(notice) = self.snapshot.as_ref().and_then(|shot| {
            shot.deleting
                .then(|| model::deletion_notice(shot, self.lang))
                .flatten()
        }) {
            return notice;
        }
        let idle = self.message.is_none() && self.saving.is_none() && self.confirm.is_none();
        if idle {
            if let Some(notice) = self.orphan_notice_if_visible() {
                return notice;
            }
        }
        if let Some(notice) = self.snapshot.as_ref().and_then(|shot| {
            (shot.deleting || idle)
                .then(|| model::deletion_notice(shot, self.lang))
                .flatten()
        }) {
            return notice;
        }
        model::notice_text(
            self.lang,
            self.saving.is_some(),
            self.message.as_deref(),
            self.writable,
            self.draft.as_ref(),
        )
    }

    /// The orphan notice and its target are a single UI contract: actions are available only
    /// while this exact notice wins the notice area's existing priority rules.
    fn orphan_notice_if_visible(&self) -> Option<String> {
        let shot = self.snapshot.as_ref()?;
        let idle = self.message.is_none() && self.saving.is_none() && self.confirm.is_none();
        orphan_notice_has_priority(shot, self.lang, idle)
            .then(|| model::orphan_notice(shot, self.lang))
            .flatten()
    }

    fn orphan_recovery_target_if_notice_visible(&self) -> Option<&str> {
        let shot = self.snapshot.as_ref()?;
        let idle = self.message.is_none() && self.saving.is_none() && self.confirm.is_none();
        orphan_recovery_target_if_notice_visible(shot, self.lang, idle)
    }

    /// The texts that changed: the status line, the empty page's text, the draft's line, and the
    /// selected instance's values (none is touched without a selection: its page is hidden then):
    /// its editable ones from the draft (or, for an instance the draft does not have, the saved
    /// ones), the others from the snapshot (a new instance's: "not saved").
    fn changed_texts(&mut self) -> Vec<(HWND, String)> {
        let Some(snapshot) = self.snapshot.clone() else {
            return Vec::new();
        };
        let mut wanted = vec![
            (self.status, model::status_line(&snapshot, self.lang)),
            (self.empty, model::empty_text(&snapshot, self.lang)),
            (self.notice, self.notice_text()),
        ];
        if self.has_selection() {
            let id = self.selected.clone().unwrap_or_default();
            let listed = self.selected_listed().cloned();
            let is_new = self.draft.as_ref().is_some_and(|draft| draft.is_new(&id));
            let typed = self.selected_drafted().cloned().or_else(|| {
                listed
                    .as_ref()
                    .map(|l| DraftInstance::from_saved(&l.status.saved))
            });
            for (at, (tab, _)) in TABS.iter().enumerate() {
                let mut shown = match (&listed, is_new) {
                    (Some(listed), false) => model::values(*tab, listed, self.lang),
                    _ => model::unsaved_values(*tab, &id, self.lang),
                };
                if *tab == model::Tab::Access {
                    if let Some(listed) = listed.as_ref().filter(|_| !is_new) {
                        let admin = model::admin_values(
                            &snapshot.admin,
                            &id,
                            &listed.status.saved.vault_path,
                            snapshot.revision,
                            self.selection_epoch,
                            self.lang,
                        );
                        shown[3] = admin[0].clone();
                        shown[6] = admin[1].clone();
                        shown[7] = admin[2].clone();
                        shown[8] = admin[3].clone();
                        // Slice 2C-6B: against the same current status only.
                        let [running, check] = model::generation_values(
                            listed,
                            &snapshot.admin,
                            &id,
                            &listed.status.saved.vault_path,
                            snapshot.revision,
                            self.selection_epoch,
                            self.lang,
                        );
                        shown[9] = running;
                        shown[10] = check;
                    }
                    let action = &self.pages[at][1];
                    let confirming = self.confirm.is_some();
                    wanted.push((
                        action.label,
                        t(
                            self.lang,
                            if confirming {
                                Key::AdminConfirm
                            } else {
                                Key::AdminRefresh
                            },
                        ),
                    ));
                    wanted.push((
                        action.values[0],
                        t(
                            self.lang,
                            if confirming {
                                Key::AdminBack
                            } else if self.admin_view().is_some_and(|view| {
                                matches!(view.state,
                            model::ApprovalView::Known(ref report)
                                if report.approval == crate::admin::Relation::ThisTarget)
                            }) {
                                Key::AdminRegrant
                            } else {
                                Key::AdminGrant
                            },
                        ),
                    ));
                    wanted.push((action.values[1], t(self.lang, Key::AdminRevoke)));
                    let retry = listed.as_ref().is_some_and(|listed| {
                        listed.status.deletion_block == Some(crate::state::DeletionBlock::Pending)
                    });
                    wanted.push((
                        action.button,
                        t(
                            self.lang,
                            if retry {
                                Key::DeleteRetry
                            } else {
                                Key::DeleteInstance
                            },
                        ),
                    ));
                    wanted.push((self.pages[at][2].label, self.admin_confirmation_text()));
                }
                if *tab == model::Tab::Connect {
                    let actions = &self.pages[at][CONNECT_ACTIONS];
                    let confirming = self.regeneration_context.is_some();
                    wanted.push((
                        actions.label,
                        t(
                            self.lang,
                            if confirming {
                                Key::AdminBack
                            } else {
                                Key::CopyConnectEndpoint
                            },
                        ),
                    ));
                    wanted.push((
                        actions.button,
                        t(
                            self.lang,
                            if confirming {
                                Key::AdminConfirm
                            } else {
                                Key::RegenerateToken
                            },
                        ),
                    ));
                    wanted.push((
                        self.pages[at][CONNECT_CONFIRM_NOTE].label,
                        if confirming {
                            self.admin_confirmation_text()
                        } else {
                            t(self.lang, Key::TokenClipboardNote)
                        },
                    ));
                    if let Some(listed) = listed.as_ref().filter(|_| !is_new) {
                        let admin = model::admin_values(
                            &snapshot.admin,
                            &id,
                            &listed.status.saved.vault_path,
                            snapshot.revision,
                            self.selection_epoch,
                            self.lang,
                        );
                        shown[5] = admin[0].clone();
                        shown[6] = model::generation_values(
                            listed,
                            &snapshot.admin,
                            &id,
                            &listed.status.saved.vault_path,
                            snapshot.revision,
                            self.selection_epoch,
                            self.lang,
                        )[1]
                        .clone();
                        shown[7] = t(
                            self.lang,
                            if snapshot.admin.controller_ended {
                                Key::DialogControllerEnded
                            } else if listed.status.deletion_block
                                == Some(crate::state::DeletionBlock::Pending)
                            {
                                Key::TokenPendingDeletion
                            } else if listed.status.deletion_block.is_some()
                                || snapshot.edit.writable != Writable::Yes
                            {
                                Key::TokenUnavailable
                            } else {
                                match self.admin_view().map(|view| &view.state) {
                                    Some(model::ApprovalView::Known(report)) => match report
                                        .approval
                                    {
                                        crate::admin::Relation::ThisTarget => Key::TokenCanRequest,
                                        crate::admin::Relation::None => Key::TokenNotApproved,
                                        crate::admin::Relation::OtherTarget => {
                                            Key::TokenOtherTarget
                                        }
                                        crate::admin::Relation::TargetUnverified => {
                                            Key::TokenUnverified
                                        }
                                    },
                                    _ => Key::TokenUnverified,
                                }
                            },
                        );
                    }
                }
                let mut values = shown.into_iter();
                for row in self.pages[at].iter().filter(|row| row.holds_values) {
                    for (part, hwnd) in row.values.iter().enumerate() {
                        if hwnd.is_null() {
                            continue;
                        }
                        let Some(text) = values.next() else {
                            continue;
                        };
                        match (part, row.edit) {
                            (0, Some(Field::ServerAutostart)) => {} // a check box
                            (0, Some(field)) => {
                                let typed = typed
                                    .as_ref()
                                    .and_then(|typed| typed.text(field))
                                    .unwrap_or_default();
                                wanted.push((*hwnd, typed.to_owned()));
                            }
                            _ => wanted.push((*hwnd, text)),
                        }
                    }
                }
            }
        }
        wanted
            .into_iter()
            .filter(|(hwnd, text)| {
                let key = *hwnd as usize;
                if self.texts.get(&key) == Some(text) {
                    return false;
                }
                self.texts.insert(key, text.clone());
                true
            })
            .collect()
    }

    /// The check boxes whose state changes (the selected instance's, from the draft).
    fn changed_checks(&mut self) -> Vec<(HWND, bool)> {
        let on = self
            .selected_drafted()
            .map(|typed| typed.server_autostart)
            .or_else(|| {
                self.selected_listed()
                    .map(|listed| listed.status.saved.server_autostart)
            });
        let Some(on) = on else {
            return Vec::new();
        };
        let boxes: Vec<HWND> = self
            .editors
            .iter()
            .filter(|(_, field)| *field == Field::ServerAutostart)
            .map(|(hwnd, _)| *hwnd)
            .collect();
        boxes
            .into_iter()
            .filter(|hwnd| self.checks.insert(*hwnd as usize, on) != Some(on))
            .map(|hwnd| (hwnd, on))
            .collect()
    }

    /// The controls whose visibility changes: the selected page's rows when an instance is
    /// selected, else the empty page's text.
    fn changed_visibility(&mut self) -> Vec<(HWND, bool)> {
        let has = self.has_selection();
        let mut wanted = vec![
            (self.empty, !has),
            (
                self.recover,
                self.orphan_recovery_target_if_notice_visible().is_some(),
            ),
        ];
        for (at, rows) in self.pages.iter().enumerate() {
            for (row_at, row) in rows.iter().enumerate() {
                for hwnd in std::iter::once(row.label)
                    .chain(row.values)
                    .chain([row.second_name, row.button])
                {
                    if !hwnd.is_null() {
                        let confirming_hidden = at == 1
                            && row_at == 1
                            && (hwnd == row.values[1] || hwnd == row.button)
                            && self.confirm.is_some();
                        wanted.push((hwnd, has && at == self.page && !confirming_hidden));
                    }
                }
            }
        }
        wanted
            .into_iter()
            .filter(|(hwnd, show)| self.visible.insert(*hwnd as usize, *show) != Some(*show))
            .collect()
    }

    /// The controls whose enabled state changes (Slice 2C-4): the draft's controls while the
    /// selected instance can be edited; Add, Apply and the taking back while a save can be asked
    /// for (and there is something for them to do); OK and Cancel unless a save waits for its
    /// result (OK also not when there are changes that cannot be saved now).
    fn changed_enables(&mut self) -> Vec<(HWND, bool)> {
        let editable = self.editable_now();
        let locked = self.admin_operation_locked();
        let can_save = self.writable == Writable::Yes && self.saving.is_none() && !locked;
        let dirty = self.draft.as_ref().is_some_and(Draft::dirty);
        let count = self
            .draft
            .as_ref()
            .map_or(0, |draft| draft.instances().len());
        let selected_new = self
            .selected
            .as_deref()
            .zip(self.draft.as_ref())
            .is_some_and(|(id, draft)| draft.is_new(id));
        let mut wanted: Vec<(HWND, bool)> = self
            .editors
            .iter()
            .map(|(hwnd, _)| (*hwnd, editable))
            .collect();
        for row in self.pages.iter().flatten() {
            if row.holds_values && !row.button.is_null() {
                wanted.push((row.button, editable));
            }
        }
        wanted.extend([
            (self.list, !locked),
            // UAT-06-B2: never disabled (the pages' controls are its children); page changes are
            // refused where they are asked for (`TCN_SELCHANGING`, `turn_page`, `on_page_change`).
            (self.tab, true),
            (
                self.add,
                can_save && self.draft.is_some() && count < crate::settings::MAX_INSTANCES,
            ),
            (self.discard, can_save && selected_new),
            (
                self.recover,
                self.orphan_recovery_target_if_notice_visible().is_some()
                    && self.snapshot.as_ref().is_some_and(|shot| {
                        shot.controller == model::ControllerHealth::Live
                            && shot.edit.writable == Writable::Yes
                            && !shot.admin.busy
                            && !shot.deleting
                            && shot.deletions_available
                    })
                    && !dirty
                    && !self.admin_requesting
                    && self.saving.is_none()
                    && self.confirm.is_none(),
            ),
            (self.apply, can_save && dirty),
            (
                self.ok,
                self.saving.is_none() && !locked && !(dirty && self.writable != Writable::Yes),
            ),
            (self.close, self.saving.is_none() && !self.admin_busy()),
        ]);
        if let Some(actions) = self
            .pages
            .get(CONNECT_PAGE)
            .and_then(|rows| rows.get(CONNECT_ACTIONS))
        {
            let saved = self
                .selected_listed()
                .filter(|row| self.saved_in_basis(&row.status.id));
            let confirming = self.regeneration_context.is_some();
            wanted.push((
                actions.label,
                confirming || saved.and_then(model::connect_endpoint).is_some() && !locked,
            ));
            let regeneration_recovered = saved.is_some_and(|row| {
                matches!(
                    row.status.regeneration,
                    None | Some(crate::manager::RegenerationStatus::Recovered)
                )
            });
            let token_controls =
                saved.is_some() && regeneration_recovered && self.saving.is_none() && !locked;
            wanted.push((actions.values[0], token_controls));
            wanted.push((actions.values[1], token_controls));
            wanted.push((
                actions.button,
                self.regeneration_allowed() && (!confirming || self.confirm_ready()),
            ));
        }
        if let Some(actions) = self.pages.get(1).and_then(|rows| rows.get(1)) {
            let selected_saved = self
                .selected_listed()
                .is_some_and(|listed| self.saved_in_basis(&listed.status.id))
                && !selected_new;
            let healthy = self.snapshot.as_ref().is_some_and(|shot| {
                shot.controller == model::ControllerHealth::Live
                    && shot.edit.writable == Writable::Yes
                    && !shot.admin.controller_ended
            });
            let target_matches = self.selected_listed().is_some_and(|listed| {
                saved_grant_target(
                    self.draft.as_ref(),
                    &listed.status.id,
                    &listed.status.saved.vault_path,
                )
            });
            let ordinary = selected_saved
                && self.selected_listed().is_some_and(|listed| {
                    matches!(
                        listed.status.regeneration,
                        None | Some(crate::manager::RegenerationStatus::Recovered)
                    )
                })
                && healthy
                && self.saving.is_none()
                && !self.admin_requesting
                && !self.snapshot.as_ref().is_some_and(|shot| shot.admin.busy);
            wanted.push((
                actions.label,
                ordinary && (self.confirm.is_none() || self.confirm_ready()),
            ));
            wanted.push((
                actions.values[0],
                ordinary && (self.confirm.is_some() || target_matches),
            ));
            wanted.push((actions.values[1], ordinary && self.confirm.is_none()));
            let deletion_allowed = self
                .selected_listed()
                .is_some_and(|listed| self.deletion_allowed(&listed.status.id));
            wanted.push((
                actions.button,
                ordinary && self.confirm.is_none() && deletion_allowed,
            ));
        }
        wanted
            .into_iter()
            .filter(|(hwnd, on)| self.enabled.insert(*hwnd as usize, *on) != Some(*on))
            .collect()
    }

    /// The list as it is to be shown now (the draft's names and instances), into `plan`: single
    /// cells when the same instances are listed in the same order, else the whole list again with
    /// the selection following the instance id.
    fn list_plan(&mut self, plan: &mut Plan) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let rows = model::edit_rows(&snapshot, self.draft.as_ref(), self.lang);
        plan.list = Some(self.list);
        let same_order =
            rows.len() == self.rows.len() && rows.iter().zip(&self.rows).all(|(a, b)| a.id == b.id);
        if same_order {
            for (at, (new, old)) in rows.iter().zip(&self.rows).enumerate() {
                if new.name != old.name {
                    plan.cells.push((at, 0, new.name.clone()));
                }
                if new.state != old.state {
                    plan.cells.push((at, 1, new.state.clone()));
                }
            }
            // A selection made by this module (an added instance) is shown in the list too.
            let row = self
                .selected
                .as_deref()
                .and_then(|id| rows.iter().position(|row| row.id == id));
            if row != self.selected_row {
                self.selected_row = row;
                plan.select = Some(row);
            }
        } else {
            let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
            let row = model::reselect(self.selected.as_deref(), self.selected_row, &ids);
            set_selection(self, row.map(|at| ids[at].to_owned()));
            self.selected_row = row;
            plan.rebuild = Some(rows.clone());
            plan.select = Some(row);
        }
        self.rows = rows;
    }

    /// Everything a change of the draft, the selection or the save's state may change, into
    /// `plan`, and the self-test's view of the draft.
    fn refresh_plan(&mut self, plan: &mut Plan) {
        plan.fallback = Some((self.dialog, self.list));
        self.list_plan(plan);
        plan.texts.extend(self.changed_texts());
        plan.checks.extend(self.changed_checks());
        plan.shows.extend(self.changed_visibility());
        plan.enables.extend(self.changed_enables());
        publish_probe(self);
    }
}

fn orphan_notice_has_priority(snapshot: &DialogSnapshot, lang: Lang, idle: bool) -> bool {
    !(snapshot.deleting && model::deletion_notice(snapshot, lang).is_some())
        && idle
        && model::orphan_notice(snapshot, lang).is_some()
}

fn orphan_recovery_target_if_notice_visible(
    snapshot: &DialogSnapshot,
    lang: Lang,
    idle: bool,
) -> Option<&str> {
    orphan_notice_has_priority(snapshot, lang, idle)
        .then(|| model::displayed_orphan_target(snapshot))
        .flatten()
}

/// Runs `f` on the window's state, unless it is borrowed now (then this is a call from inside one
/// of this module's own control calls: nothing is done) or there is none.
fn with_gui<R>(f: impl FnOnce(&mut Gui) -> R) -> Option<R> {
    GUI.with(|gui| {
        gui.try_borrow_mut()
            .ok()
            .and_then(|mut gui| gui.as_mut().map(f))
    })
}

/// What a change does to the window, decided under the state's borrow, carried out after it.
#[derive(Default)]
struct Plan {
    list: Option<HWND>,
    /// The whole list again (the instances changed), or single cells (row, column, text).
    rebuild: Option<Vec<ListRow>>,
    cells: Vec<(usize, i32, String)>,
    /// Select this row (or none) in the list.
    select: Option<Option<usize>>,
    texts: Vec<(HWND, String)>,
    shows: Vec<(HWND, bool)>,
    /// Slice 2C-4: controls enabled or not, check boxes checked or not, the page to show (on this
    /// tab control), and the control to give the focus to (in this dialog).
    enables: Vec<(HWND, bool)>,
    checks: Vec<(HWND, bool)>,
    page: Option<(HWND, usize)>,
    focus: Option<(HWND, HWND)>,
    /// The dialog and its list: where a focus goes that is left on a control just disabled.
    fallback: Option<(HWND, HWND)>,
    selection_changed: bool,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// While it lives, the list's notifications are this module's own changes (`OURS`); dropped, the
/// state before it is back (an outer guard's stays on).
struct Ours(bool);

impl Ours {
    fn hold() -> Self {
        Ours(OURS.with(|ours| ours.replace(true)))
    }
}

impl Drop for Ours {
    fn drop(&mut self) {
        OURS.with(|ours| ours.set(self.0));
    }
}

/// Carries out a plan. The controls' own notifications of these changes (the list's, an edit's
/// `EN_CHANGE` for a text set here, a check box's) are ignored (`OURS`): only a person's input
/// changes the draft.
fn run(plan: Plan) {
    let ours = Ours::hold();
    if let Some(list) = plan.list {
        if let Some(rows) = &plan.rebuild {
            // SAFETY: messages to our own list view, with items that live for each call.
            unsafe {
                SendMessageW(list, LVM_DELETEALLITEMS, 0, 0);
                for (at, row) in rows.iter().enumerate() {
                    let mut name = wide(&row.name);
                    let item = LVITEMW {
                        mask: 0x1, // LVIF_TEXT
                        iItem: at as i32,
                        pszText: name.as_mut_ptr(),
                        ..Default::default()
                    };
                    SendMessageW(list, LVM_INSERTITEMW, 0, &item as *const _ as LPARAM);
                    set_cell(list, at, 1, &row.state);
                }
            }
        }
        for (row, column, text) in &plan.cells {
            set_cell(list, *row, *column, text);
        }
        if let Some(select) = plan.select {
            const LVIS_FOCUSED: u32 = 0x1;
            const LVIS_SELECTED: u32 = 0x2;
            let state = |row: usize, on: bool| LVITEMW {
                stateMask: LVIS_SELECTED | LVIS_FOCUSED,
                state: if on { LVIS_SELECTED | LVIS_FOCUSED } else { 0 },
                iItem: row as i32,
                ..Default::default()
            };
            // SAFETY: messages to our own list view, with an item that lives for the call.
            unsafe {
                let none = state(0, false);
                SendMessageW(
                    list,
                    LVM_SETITEMSTATE,
                    usize::MAX,
                    &none as *const _ as LPARAM,
                );
                if let Some(row) = select {
                    let on = state(row, true);
                    SendMessageW(list, LVM_SETITEMSTATE, row, &on as *const _ as LPARAM);
                    SendMessageW(list, LVM_ENSUREVISIBLE, row, 0);
                }
            }
        }
    }
    if let Some((tab, page)) = plan.page {
        // SAFETY: a message to our own tab control (it sends no notification for it).
        unsafe { SendMessageW(tab, TCM_SETCURSEL, page, 0) };
    }
    let texts_on: Vec<HWND> = plan.texts.iter().map(|(hwnd, _)| *hwnd).collect();
    for (hwnd, text) in plan.texts {
        let text = wide(&text);
        // SAFETY: one of our own controls; the text lives for the call.
        unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
    }
    relayout_for_texts(&texts_on);
    for (hwnd, on) in plan.checks {
        // SAFETY: one of our own check boxes.
        unsafe { SendMessageW(hwnd, BM_SETCHECK, usize::from(on) * BST_CHECKED, 0) };
    }
    for (hwnd, show) in plan.shows {
        // SAFETY: one of our own controls.
        unsafe { ShowWindow(hwnd, if show { SW_SHOW } else { SW_HIDE }) };
    }
    let disabled_any = plan.enables.iter().any(|(_, on)| !on);
    for (hwnd, on) in plan.enables {
        // SAFETY: one of our own controls.
        let was_disabled = unsafe { EnableWindow(hwnd, i32::from(on)) } != 0;
        // UAT-11-B3: enabling or disabling repaints a control's client area only; its frame (the
        // list's themed border, drawn for the state it has) kept the old state's colour until the
        // window was painted again. A control whose state changed has its frame marked to be
        // painted again (at the next WM_PAINT; nothing painted here).
        if was_disabled == on {
            // SAFETY: one of our own controls; no rectangle or region (the whole of it).
            let asked = unsafe {
                RedrawWindow(
                    hwnd,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    RDW_INVALIDATE | RDW_FRAME,
                )
            } != 0;
            // SAFETY: a question about one of our own controls.
            if asked
                && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(hwnd) }
                    == ids::LIST
            {
                LIST_FRAME_REPAINTS.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    if let (true, Some((dialog, list))) = (disabled_any, plan.fallback) {
        // A focus left on a control just disabled (Apply, while its save runs) goes to the list,
        // never stays where the keyboard cannot use it.
        // SAFETY: questions about, and the focus within, our own dialog.
        unsafe {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
            let focus = GetFocus();
            if !focus.is_null()
                && IsWindowEnabled(focus) == 0
                && (focus == dialog || IsChild(dialog, focus) != 0)
            {
                SendMessageW(dialog, WM_NEXTDLGCTL, list as WPARAM, 1);
            }
        }
    }
    if let Some((dialog, control)) = plan.focus {
        // SAFETY: the focus within our own dialog.
        unsafe { SendMessageW(dialog, WM_NEXTDLGCTL, control as WPARAM, 1) };
    }
    drop(ours);
    let expired = TOKEN_DISPLAY.with(|slot| {
        slot.borrow().as_ref().is_some_and(|shown| {
            connect_context(shown.selection.generation).as_ref() != Some(shown)
        })
    });
    if expired {
        clear_connect();
    }
}

/// UAT-11-B1: a page's texts changed (a value, a note): its rows may need other heights, so the
/// page is measured and laid out again, after this message (posted once for any number of
/// changes; a layout before it is handled does its work).
fn relayout_for_texts(changed: &[HWND]) {
    let Some((dialog, host)) = with_gui(|gui| (gui.dialog, gui.pages_host)) else {
        return;
    };
    // SAFETY: questions about our own controls.
    let on_page = changed
        .iter()
        .any(|hwnd| !hwnd.is_null() && unsafe { GetParent(*hwnd) } == host);
    if on_page && !RELAYOUT_POSTED.with(|posted| posted.replace(true)) {
        // SAFETY: a message to our own dialog, handled by its procedure.
        if unsafe { PostMessageW(dialog, WM_RELAYOUT, 0, 0) } == 0 {
            RELAYOUT_POSTED.with(|posted| posted.set(false));
        }
    }
}

fn set_cell(list: HWND, row: usize, column: i32, text: &str) {
    let mut text = wide(text);
    let item = LVITEMW {
        iSubItem: column,
        pszText: text.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: a message to our own list view, with an item that lives for the call.
    unsafe { SendMessageW(list, LVM_SETITEMTEXTW, row, &item as *const _ as LPARAM) };
}

/// Puts a snapshot (offer number `version`) on the window: the list (kept in place when only its
/// texts changed, so its focus and scroll stay; made again when the instances changed, the
/// selection following the instance id), the selected instance's values and the status line.
///
/// Slice 2C-4: the draft is made from the first snapshot whose settings can be edited; while it
/// changes nothing it follows the settings in force; otherwise nothing in a snapshot touches it (a
/// supervisor's report changes the read-only values, never what is typed). A result of this
/// dialog's own save is taken here: a save that took makes the settings now in force its new
/// basis; any other result leaves the draft as it is, and says what happened.
fn apply_snapshot(snapshot: Rc<DialogSnapshot>, version: u64) {
    let plan = with_gui(|gui| {
        if version <= gui.version {
            return None;
        }
        let revision_changed = gui
            .snapshot
            .as_ref()
            .is_some_and(|old| old.revision != snapshot.revision);
        gui.version = version;
        gui.snapshot = Some(Rc::clone(&snapshot));
        gui.writable = snapshot.edit.writable;
        if snapshot.admin.dispatch_ack != gui.admin_ack_seen {
            gui.admin_ack_seen = snapshot.admin.dispatch_ack;
            gui.admin_requesting = false;
            gui.admin_requesting_change = false;
        }
        if snapshot.controller != model::ControllerHealth::Live
            || snapshot.edit.writable != Writable::Yes
            || snapshot.admin.controller_ended
        {
            gui.admin_requesting = false;
            gui.admin_requesting_change = false;
        }
        let confirmation_invalid = gui.confirm.as_ref().is_some_and(|confirm| {
            snapshot.controller != model::ControllerHealth::Live
                || snapshot.edit.writable != Writable::Yes
                || snapshot.admin.controller_ended
                || snapshot.revision != confirm.revision
                || (confirm.action == AdminAction::Delete
                    && !gui.deletion_allowed(&confirm.instance_id))
                || (confirm.action == AdminAction::Regenerate && (!gui.regeneration_allowed()
                    || gui.regeneration_context.as_ref().is_none_or(|ctx| !snapshot.instances.iter().any(|item| {
                        item.status.id == confirm.instance_id && item.status.snapshot.launch == ctx.launch
                            && item.status.snapshot.generation == ctx.running
                            && gui.admin_view().is_some_and(|view| matches!(&view.state,
                                model::ApprovalView::Known(report) if report.generation == ctx.approval))
                    }))))
                || snapshot.instances.iter().all(|item| {
                    item.status.id != confirm.instance_id
                        || item.status.saved.vault_path != confirm.saved_target
                })
        });
        if confirmation_invalid {
            gui.confirm = None;
            gui.regeneration_context = None;
            gui.message = Some(t(
                gui.lang,
                if snapshot.controller != model::ControllerHealth::Live
                    || snapshot.admin.controller_ended
                {
                    Key::DialogControllerEnded
                } else {
                    Key::AdminStatusUnknown
                },
            ));
        }
        let basis = snapshot.edit.basis.as_ref();
        // Held now: the instances whose target this save changed that the manager holds (review
        // round 1, S2C4-11: a target set back to the one first known is not held, and not said to
        // be).
        let held = |targets: &[String]| {
            snapshot.instances.iter().any(|instance| {
                targets.contains(&instance.status.id)
                    && instance.status.hold == Some(crate::manager::Hold::TargetChanged)
            })
        };
        match gui.track.on_view(&snapshot.edit.save) {
            Some(Resolution::Settled(Settled::NotSent)) => {
                gui.saving = None;
                gui.message = Some(t(gui.lang, Key::NoticeNotSent));
            }
            Some(Resolution::Settled(Settled::Done { outcome, applied })) => {
                let saving = gui.saving.take();
                if outcome == SaveOutcome::Saved {
                    if let (Some(draft), Some(basis)) = (gui.draft.as_mut(), basis) {
                        draft.rebase(basis.clone());
                    }
                }
                if outcome == SaveOutcome::Unknown {
                    // Its real result may still come (its thread ended first): what the draft
                    // was then is kept, so a later edit is never lost by it.
                    gui.unknown = Some((saving.clone().unwrap_or_default(), gui.draft.clone()));
                }
                let targets = saving.map(|s| s.targets).unwrap_or_default();
                gui.message = Some(model::outcome_text(
                    &outcome,
                    applied,
                    held(&targets),
                    gui.lang,
                ));
            }
            Some(Resolution::Late(Settled::Done { outcome, applied })) => {
                // Once, for that request only; the dialog never closes by itself for it.
                let (saving, then) = gui.unknown.take().unwrap_or_default();
                if outcome == SaveOutcome::Saved {
                    if let (Some(draft), Some(basis)) = (gui.draft.as_mut(), basis) {
                        if then.as_ref() == Some(&*draft) {
                            draft.rebase(basis.clone());
                        } else {
                            draft.rebase_keeping_edits(basis.clone());
                        }
                    }
                }
                gui.message = Some(format!(
                    "{}{}",
                    t(gui.lang, Key::NoticeSaveResolved),
                    model::outcome_text(&outcome, applied, held(&saving.targets), gui.lang)
                ));
            }
            Some(Resolution::Late(Settled::NotSent)) | None => {}
        }
        if gui.saving.is_none() {
            match (gui.draft.as_mut(), basis) {
                (None, Some(basis)) if gui.writable == Writable::Yes => {
                    gui.draft = Some(Draft::new(basis.clone()));
                }
                (Some(draft), Some(basis)) if !draft.dirty() && draft.basis() != basis => {
                    *draft = Draft::new(basis.clone());
                }
                _ => {}
            }
        }
        let before = gui.selection_epoch;
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        Some((
            plan,
            gui.selection_epoch != before || revision_changed,
            // R2-01: a confirmation still shown is measured again (its note may have changed with
            // the snapshot; until then `confirm_ready` holds it unmeasured).
            confirmation_invalid || gui.confirm.is_some(),
        ))
    })
    .flatten();
    if let Some((plan, changed, measure_again)) = plan {
        run(plan);
        if changed {
            post_selection_changed();
        }
        if measure_again {
            relayout(current());
        }
        UPDATES.fetch_add(1, Ordering::SeqCst);
    }
}

/// The user selected another row (or none): its details are shown.
fn on_user_selection() {
    let Some(list) = with_gui(|gui| gui.list) else {
        return;
    };
    const LVNI_SELECTED: isize = 0x2;
    // SAFETY: a query to our own list view.
    let row = unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED) };
    let plan = with_gui(|gui| {
        if gui.admin_operation_locked() {
            return (
                Plan {
                    list: Some(gui.list),
                    select: Some(gui.selected_row),
                    ..Plan::default()
                },
                false,
                gui.tab,
                false,
            );
        }
        let row = usize::try_from(row)
            .ok()
            .filter(|row| *row < gui.rows.len());
        gui.selected_row = row;
        let changed = set_selection(gui, row.map(|at| gui.rows[at].id.clone()));
        // The draft's values of the instance now selected (each instance keeps its own).
        let mut plan = Plan {
            fallback: Some((gui.dialog, gui.list)),
            ..Plan::default()
        };
        plan.texts = gui.changed_texts();
        plan.checks = gui.changed_checks();
        plan.shows = gui.changed_visibility();
        plan.enables = gui.changed_enables();
        publish_probe(gui);
        (plan, row.is_none(), gui.tab, changed)
    });
    let Some((plan, none, tab, changed)) = plan else {
        return;
    };
    run(plan);
    if changed {
        post_selection_changed();
    }
    if none {
        // Nothing selected: the page's fields are hidden; a focus left on one goes to the list
        // (review round 1, S2C3-07), never stays on a hidden control.
        // SAFETY: questions about, and the focus within, our own dialog.
        unsafe {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
            if IsChild(tab, GetFocus()) != 0 {
                SetFocus(list);
            }
        }
    }
}

/// `EN_CHANGE`: an edit's text changed.
const EN_CHANGE: usize = 0x0300;

/// What a control of the draft says now.
enum Typed {
    Text(String),
    Check(bool),
}

/// A control's text, read on its own thread.
fn text_of(hwnd: HWND) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    // SAFETY: one of our own controls; the buffer lives for the call and is one longer than the
    // text, for its NUL.
    unsafe {
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buffer = vec![0u16; length + 1];
        let copied = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32).max(0);
        String::from_utf16_lossy(&buffer[..copied as usize])
    }
}

/// A person typed in, or clicked, one of the draft's controls (Slice 2C-4): the draft of the
/// selected instance takes it. A change made by this module itself (`OURS`) is not one.
fn on_field_changed(control: HWND) {
    if OURS.with(Cell::get) {
        return;
    }
    let Some(field) = with_gui(|gui| {
        gui.editors
            .iter()
            .find(|(hwnd, _)| *hwnd == control)
            .map(|(_, field)| *field)
    })
    .flatten() else {
        return;
    };
    // Read before the state is borrowed (a query to our own control; nothing comes back here).
    let typed = if field == Field::ServerAutostart {
        // SAFETY: a query to our own check box.
        Typed::Check(unsafe { SendMessageW(control, BM_GETCHECK, 0, 0) } as usize == BST_CHECKED)
    } else {
        Typed::Text(text_of(control))
    };
    let plan = with_gui(|gui| {
        let key = control as usize;
        let id = gui.selected.clone();
        let taken = match (gui.editable_now(), id, gui.draft.as_mut(), &typed) {
            (true, Some(id), Some(draft), Typed::Text(text)) => {
                gui.texts.insert(key, text.clone());
                draft.set_text(&id, field, text);
                true
            }
            (true, Some(id), Some(draft), Typed::Check(on)) => {
                gui.checks.insert(key, *on);
                draft.set_autostart(&id, *on);
                true
            }
            _ => false,
        };
        if taken {
            gui.message = None;
            gui.discard_armed = false;
        } else {
            // Not editable now (a save runs): the control shows the draft again.
            gui.texts.remove(&key);
            gui.checks.remove(&key);
        }
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        plan
    });
    if let Some(plan) = plan {
        run(plan);
    }
}

/// The ids of the pages' buttons (the target's Browse).
fn is_browse(id: i32) -> bool {
    let row = model::field_row(Field::TargetVault);
    id == ids::page(model::field_page(Field::TargetVault), row, 4)
}

/// The three compact Access buttons: refresh/execute, approve/back, revoke. Confirmation is
/// local to this window; only its second click produces an immutable request for the owner UI.
fn on_admin_button(dialog: HWND, button: usize) {
    let generation = generation_of(dialog);
    // R2-01: a confirmation is carried out only as it is measured right now (its note as shown,
    // at this size and DPI), never on a fit an earlier layout left behind.
    if button == 0 && with_gui(|gui| gui.confirm.is_some()).unwrap_or(false) {
        relayout(dialog);
    }
    let mut reveal_to = None;
    let decision = with_gui(|gui| {
        if gui.regeneration_context.is_some() {
            return Decision::Nothing;
        }
        if gui.saving.is_some()
            || gui.admin_busy()
            || gui.admin_requesting
            || gui.snapshot.as_ref().is_some_and(|shot| shot.admin.busy)
        {
            return Decision::Nothing;
        }
        let Some(shot) = gui.snapshot.as_ref() else {
            return Decision::Nothing;
        };
        if shot.controller != model::ControllerHealth::Live
            || shot.edit.writable != Writable::Yes
            || shot.admin.controller_ended
        {
            return Decision::Nothing;
        }
        let Some(listed) = gui.selected_listed() else {
            return Decision::Nothing;
        };
        let id = listed.status.id.clone();
        let target = listed.status.saved.vault_path.clone();
        let revision = shot.revision;
        let epoch = gui.selection_epoch;
        let is_new = gui.draft.as_ref().is_some_and(|draft| draft.is_new(&id));
        if is_new {
            return Decision::Nothing;
        }
        let mut event = None;
        if let Some(confirm) = gui.confirm.clone() {
            match button {
                // R2-01: the window is too small for the confirmation (or it is not measured yet):
                // nothing is asked for; the confirmation stays, Back, Cancel, X and Esc still work.
                0 if !gui.confirm_ready() => {
                    gui.message = Some(t(gui.lang, Key::AdminConfirmResize));
                }
                // UAT-11-B2: it fits, but the page is scrolled so that the action row and the
                // whole note are not shown at once now: nothing is asked for; they are scrolled
                // into view, to be confirmed again. UAT11-02: nor while the window does not
                // show them now (hidden, minimized, another page, a control hidden or outside the
                // page area, the note not whole): checked here, whatever the button's state.
                0 if !gui.confirm_shown_now() => {
                    gui.message = Some(t(gui.lang, Key::AdminConfirmScroll));
                    reveal_to = gui.confirm_reveal();
                }
                0 if confirm.generation == generation
                    && confirmation_matches(&confirm, &id, &target, revision, epoch)
                    && gui.saved_in_basis(&id) =>
                {
                    gui.clear_scroll_hint();
                    if confirm.action == AdminAction::Delete
                        && (gui.page != ACCESS_PAGE || !gui.deletion_allowed(&id))
                    {
                        gui.confirm = None;
                        return Decision::Nothing;
                    }
                    if confirm.action == AdminAction::Approve {
                        let matches = saved_grant_target(gui.draft.as_ref(), &id, &target);
                        if !matches {
                            gui.confirm = None;
                            gui.message = Some(t(gui.lang, Key::AdminSaveTargetFirst));
                        } else {
                            ADMIN_ASK.with(|slot| *slot.borrow_mut() = Some(confirm));
                            gui.confirm = None;
                            gui.admin_requesting = true;
                            gui.admin_requesting_change = true;
                            event = Some(EVENT_ADMIN);
                        }
                    } else {
                        ADMIN_ASK.with(|slot| *slot.borrow_mut() = Some(confirm));
                        gui.confirm = None;
                        gui.admin_requesting = true;
                        gui.admin_requesting_change = true;
                        event = Some(EVENT_ADMIN);
                    }
                }
                1 => {
                    gui.confirm = None;
                    gui.message = None;
                }
                _ => {
                    gui.confirm = None;
                    gui.message = Some(t(gui.lang, Key::AdminStatusUnknown));
                }
            }
        } else {
            let action = match button {
                0 => AdminAction::Status,
                1 => AdminAction::Approve,
                2 => AdminAction::Withdraw,
                3 if gui.page == ACCESS_PAGE && gui.deletion_allowed(&id) => AdminAction::Delete,
                _ => return Decision::Nothing,
            };
            // R2-06: as `changed_enables` says: only an instance of the saved settings (not one
            // the manager still lists after it left them) is confirmed for, or asked about.
            if !gui.saved_in_basis(&id) {
                return Decision::Nothing;
            }
            if action == AdminAction::Approve
                && !saved_grant_target(gui.draft.as_ref(), &id, &target)
            {
                gui.message = Some(t(gui.lang, Key::AdminSaveTargetFirst));
            } else {
                let ask = AdminAsk {
                    generation,
                    action,
                    instance_id: id,
                    saved_target: target,
                    revision,
                    selection_epoch: epoch,
                };
                if action == AdminAction::Status {
                    ADMIN_ASK.with(|slot| *slot.borrow_mut() = Some(ask));
                    gui.admin_requesting = true;
                    gui.admin_requesting_change = false;
                    event = Some(EVENT_ADMIN);
                } else {
                    // R2-01: a new confirmation is unmeasured until `relayout` (below) measures
                    // it: nothing of an earlier one, or of the page before it, carries over.
                    gui.confirm = Some(ask);
                    gui.confirm_fits = false;
                    gui.confirm_measured = None;
                    gui.message = None;
                }
            }
        }
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        Decision::Plan(Box::new(plan), event)
    })
    .unwrap_or(Decision::Nothing);
    carry_out(dialog, decision);
    relayout(dialog);
    if let Some(position) = reveal_to {
        scroll_to(position);
    }
}

/// Cancel, Esc or the close button (Slice 2C-4): unsaved changes are thrown away only when Cancel
/// is asked twice (the first time says what would be lost); never while a save waits for its result
/// (that would look like the save was called off: it is not). What was saved before stays saved;
/// the file is never written by closing.
fn on_cancel(dialog: HWND) {
    let decision = with_gui(|gui| {
        let dirty = gui.draft.as_ref().is_some_and(Draft::dirty);
        if gui.admin_busy() {
            gui.message = Some(t(gui.lang, Key::AdminChecking));
        } else if gui.confirm.take().is_some() {
            gui.message = None;
        } else if gui.saving.is_some() {
            gui.message = Some(t(gui.lang, Key::NoticeCloseWhileSaving));
        } else if dirty && !gui.discard_armed {
            gui.discard_armed = true;
            gui.message = Some(t(gui.lang, Key::NoticeDiscardArmed));
        } else {
            return Decision::Close;
        }
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        Decision::Plan(Box::new(plan), None)
    })
    .unwrap_or(Decision::Close);
    carry_out(dialog, decision);
    relayout(dialog);
}

fn carry_out(dialog: HWND, decision: Decision) {
    match decision {
        Decision::Nothing => {}
        Decision::Close => {
            post(dialog, EVENT_CLOSE);
        }
        Decision::Plan(plan, event) => {
            let selection_changed = plan.selection_changed;
            run(*plan);
            if selection_changed {
                post_selection_changed();
            }
            if let Some(event) = event {
                // Self-test: "posted", and never arrives (the UI's watch timer finds the request).
                let lost = event == EVENT_SAVE && fault::take(Fault::SaveEventLost);
                if !lost && !post(dialog, event) && event == EVENT_SAVE {
                    // Not even posted: the UI never hears of it unless its watch timer looks
                    // (`save_waiting`). Taken back now, and said so: nothing was written.
                    let taken = SAVE_ASK.with(|ask| ask.borrow_mut().take()).is_some();
                    if taken {
                        if let Some(plan) = with_gui(|gui| {
                            gui.saving = None;
                            gui.message = Some(t(gui.lang, Key::NoticeNotSent));
                            let mut plan = Plan::default();
                            gui.refresh_plan(&mut plan);
                            plan
                        }) {
                            run(plan);
                        }
                    }
                }
            }
        }
    }
}

/// Apply (`close_after` false) or OK (true), Slice 2C-4. Nothing while a save waits for its result.
/// With no change: OK closes, Apply says there is nothing to save. A draft the rules refuse is not
/// handed on: the refusal is said, and the instance and field it is about are shown and focused.
/// Else the draft, as checked settings, and the file it was made from are handed to the UI
/// (`SAVE_ASK`, `EVENT_SAVE`), which hands them to the operations thread; the dialog then waits for
/// the result (nothing can be edited, added, applied or closed by the person meanwhile).
fn on_save(dialog: HWND, close_after: bool) {
    let generation = generation_of(dialog);
    let decision = with_gui(|gui| {
        if gui.saving.is_some() || gui.confirm.is_some() || gui.admin_busy() {
            return Decision::Nothing;
        }
        let lang = gui.lang;
        let Some(draft) = gui.draft.as_ref() else {
            return if close_after {
                Decision::Close
            } else {
                Decision::Nothing
            };
        };
        let mut plan = Plan::default();
        if !draft.dirty() {
            if close_after {
                return Decision::Close;
            }
            gui.message = Some(t(lang, Key::NoticeNoChanges));
            gui.refresh_plan(&mut plan);
            return Decision::Plan(Box::new(plan), None);
        }
        if gui.writable != Writable::Yes {
            gui.message = model::read_only_text(gui.writable, lang);
            gui.refresh_plan(&mut plan);
            return Decision::Plan(Box::new(plan), None);
        }
        match draft.check() {
            Err(problem) => {
                gui.message = Some(model::problem_text(&problem, draft, lang));
                gui.discard_armed = false;
                // Shown where it is: its instance selected, its field's page, the field focused.
                if let Some(id) = problem.id.clone() {
                    plan.selection_changed = set_selection(gui, Some(id));
                }
                if let Some(field) = problem.field {
                    gui.page = model::field_page(field);
                    plan.page = Some((gui.tab, gui.page));
                    let row = model::field_row(field);
                    let control = gui.pages[gui.page][row].values[0];
                    plan.focus = Some((gui.dialog, control));
                }
                gui.refresh_plan(&mut plan);
                Decision::Plan(Box::new(plan), None)
            }
            Ok(next) => {
                let base = draft.base();
                let targets: Vec<String> = next
                    .instances
                    .iter()
                    .filter(|instance| {
                        base.instance(&instance.id).is_some_and(|saved| {
                            !crate::settings::same_target(&saved.vault_path, &instance.vault_path)
                        })
                    })
                    .map(|instance| instance.id.clone())
                    .collect();
                let id = NEXT_SAVE.fetch_add(1, Ordering::SeqCst);
                SAVE_ASK.with(|ask| {
                    *ask.borrow_mut() = Some(SaveAsk {
                        generation,
                        id,
                        close_after,
                        basis: draft.basis().clone(),
                        next,
                    })
                });
                gui.saving = Some(Saving { targets });
                gui.track.start(id);
                gui.unknown = None;
                gui.message = None;
                gui.discard_armed = false;
                gui.refresh_plan(&mut plan);
                Decision::Plan(Box::new(plan), Some(EVENT_SAVE))
            }
        }
    })
    .unwrap_or(Decision::Nothing);
    carry_out(dialog, decision);
}

/// Add (Slice 2C-4): a new instance in the draft, with a new id, selected, its name focused.
/// Nothing is saved, started, made or approved by it; at the maximum, it says so.
fn on_add() {
    let plan = with_gui(|gui| {
        if gui.writable != Writable::Yes || gui.saving.is_some() || gui.admin_operation_locked() {
            return None;
        }
        let lang = gui.lang;
        let listed: Vec<String> = gui
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .instances
                    .iter()
                    .map(|instance| instance.status.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let draft = gui.draft.as_mut()?;
        let mut plan = Plan::default();
        // From the system's random source; if it fails, nothing is added (review round 1).
        let made = draft::new_instance_id(|id| {
            draft.taken_id(id) || listed.iter().any(|listed| listed == id)
        });
        let Ok(id) = made else {
            gui.message = Some(t(lang, Key::NoticeIdFailed));
            gui.refresh_plan(&mut plan);
            return Some(plan);
        };
        match draft.add(id.clone(), &t(lang, Key::NewInstanceStem)) {
            Ok(()) => {
                plan.selection_changed = set_selection(gui, Some(id));
                gui.page = 0;
                gui.message = None;
                gui.discard_armed = false;
                plan.page = Some((gui.tab, 0));
                let name = gui.pages[0][model::field_row(Field::Name)].values[0];
                plan.focus = Some((gui.dialog, name));
            }
            Err(_) => gui.message = Some(t(lang, Key::NoticeTooMany)),
        }
        gui.refresh_plan(&mut plan);
        Some(plan)
    })
    .flatten();
    if let Some(plan) = plan {
        let selection_changed = plan.selection_changed;
        run(plan);
        if selection_changed {
            post_selection_changed();
        }
    }
}

/// The taking back of the selected instance, if it was added in this draft (Slice 2C-4). A saved
/// instance is never removed here.
fn on_discard() {
    let plan = with_gui(|gui| {
        if gui.saving.is_some() || gui.admin_operation_locked() {
            return None;
        }
        let id = gui.selected.clone()?;
        let draft = gui.draft.as_mut()?;
        if !draft.discard_new(&id) {
            return None;
        }
        gui.message = None;
        gui.discard_armed = false;
        let before_epoch = gui.selection_epoch;
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        plan.selection_changed = gui.selection_epoch != before_epoch;
        plan.focus = Some((gui.dialog, gui.list));
        Some(plan)
    })
    .flatten();
    if let Some(plan) = plan {
        let selection_changed = plan.selection_changed;
        run(plan);
        if selection_changed {
            post_selection_changed();
        }
    }
}

/// Browse (Slice 2C-4): Windows' own file picker (`GetOpenFileNameW`) for the selected instance's
/// target. Only a file that exists can be chosen; nothing is opened, read, made or approved: the
/// chosen path goes into the draft, and nowhere else. Cancelled, the draft is as it was.
///
/// The picker runs its own modal loop on this thread (Windows' loop, not one of the tray's): it is
/// called from the dialog procedure, with no borrow held (neither the UI's nor this module's), so
/// whatever that loop dispatches meanwhile (the supervisors' reports, the controller's, the watch
/// timer, a quit, the session's end) is handled as ever, and every tray operation is still refused
/// (the dialog is shown). The settings dialog is the picker's owner, so it takes no input meanwhile.
/// If the dialog went while the picker was open (a quit destroys it, and its picker with it), the
/// result is not used; if the tray's own window went too, its loop's quit message is posted again
/// (the picker's loop may have taken it).
fn on_browse(dialog: HWND) {
    let generation = generation_of(dialog);
    // Refused while the dialog closes or the tray quits (nothing is offered then), and while
    // nothing can be edited (a save runs, the file cannot be saved, ...).
    if CLOSING.load(Ordering::SeqCst) {
        BROWSE_REFUSED.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let Some((id, current, lang)) = with_gui(|gui| {
        if !gui.editable_now() {
            return None;
        }
        let id = gui.selected.clone()?;
        let current = gui.selected_drafted()?.vault_path.clone();
        Some((id, current, gui.lang))
    })
    .flatten() else {
        BROWSE_REFUSED.fetch_add(1, Ordering::SeqCst);
        return;
    };
    // One picker at a time (review round 1, S2C4-01): a Browse delivered by the open picker's own
    // loop is refused here and changes nothing (not the open state, not a pending destruction).
    let Some(open) = PickerOpen::take() else {
        BROWSE_REFUSED.fetch_add(1, Ordering::SeqCst);
        return;
    };
    PICKERS.fetch_add(1, Ordering::SeqCst);
    let picked = pick_vault(dialog, &current, lang);
    // Ended by the one that opened it, on every way back (also when it could not be shown).
    drop(open);
    // The dialog was to go meanwhile (a quit, the session's end): it goes now, and with it the
    // tray's own window if the quit's last step waited for it. Whatever was chosen is not used.
    let owner_after = OWNER_AFTER_PICKER.swap(0, Ordering::SeqCst) as HWND;
    if DESTROY_AFTER_PICKER.swap(false, Ordering::SeqCst) || !owner_after.is_null() {
        PICKED.store(PICKED_STALE, Ordering::SeqCst);
        // SAFETY: our own dialog and the tray's own window, on their thread, with no borrow held
        // and no other modal loop of ours running; the owner's WM_DESTROY ends the message loop.
        unsafe {
            if is_alive(generation) {
                DestroyWindow(dialog);
            }
            if !owner_after.is_null() {
                DestroyWindow(owner_after);
            }
        }
        return;
    }
    // The dialog closes (a Cancel posted before, the quit's destruction not yet run): not used.
    if !is_alive(generation) || self::current() != dialog || CLOSING.load(Ordering::SeqCst) {
        PICKED.store(PICKED_STALE, Ordering::SeqCst);
        return;
    }
    let Some(path) = picked else {
        PICKED.store(PICKED_CANCELLED, Ordering::SeqCst);
        return;
    };
    let plan = with_gui(|gui| {
        let still = gui.dialog == dialog
            && gui.editable_now()
            && gui.selected.as_deref() == Some(id.as_str());
        let draft = gui.draft.as_mut().filter(|_| still)?;
        draft.set_text(&id, Field::TargetVault, &path);
        gui.message = None;
        gui.discard_armed = false;
        let mut plan = Plan::default();
        gui.refresh_plan(&mut plan);
        Some(plan)
    })
    .flatten();
    PICKED.store(
        if plan.is_some() {
            PICKED_TAKEN
        } else {
            PICKED_STALE
        },
        Ordering::SeqCst,
    );
    if let Some(plan) = plan {
        run(plan);
    }
}

/// Self-test only (a run with faults enabled): the next Browse answers with this path at once, as
/// if it had been chosen in the picker (the picker itself is opened, cancelled and closed under a
/// quit by the self-test for real; typing into Windows' own picker is the person's acceptance).
static SCRIPTED_PICK: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Self-test: the next Browse "chooses" `path` (nothing in a run without faults enabled).
pub fn script_pick(path: String) {
    if fault::enabled() {
        *SCRIPTED_PICK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
    }
}

/// Windows' file picker for a vault: `.sqlite3` first, any file second; an existing file only.
/// It starts in the folder of `current` when that is an absolute path. `None` when cancelled (or
/// it could not be shown).
fn pick_vault(owner: HWND, current: &str, lang: Lang) -> Option<String> {
    if let Some(path) = SCRIPTED_PICK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        return Some(path);
    }
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_DONTADDTORECENT, OFN_ENABLESIZING, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = format!(
        "{}\0*.sqlite3\0{}\0*.*\0\0",
        t(lang, Key::PickerFilterVault),
        t(lang, Key::PickerFilterAll)
    )
    .encode_utf16()
    .collect();
    let title = wide(&t(lang, Key::PickerTitle));
    let folder = std::path::Path::new(current)
        .parent()
        .filter(|parent| parent.is_absolute())
        .map(|parent| wide(&parent.to_string_lossy()));
    let mut file = vec![0u16; 32_768];
    // SAFETY: a zeroed OPENFILENAMEW with its size, every pointer to a buffer of ours that lives
    // for the call; the owner is our own dialog.
    let chosen = unsafe {
        let mut request: OPENFILENAMEW = std::mem::zeroed();
        request.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        request.hwndOwner = owner;
        request.lpstrFilter = filter.as_ptr();
        request.nFilterIndex = 1;
        request.lpstrFile = file.as_mut_ptr();
        request.nMaxFile = file.len() as u32;
        request.lpstrTitle = title.as_ptr();
        if let Some(folder) = &folder {
            request.lpstrInitialDir = folder.as_ptr();
        }
        request.Flags = OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR
            | OFN_DONTADDTORECENT
            | OFN_ENABLESIZING;
        GetOpenFileNameW(&mut request) != 0
    };
    if !chosen {
        return None;
    }
    let end = file
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(file.len());
    Some(String::from_utf16_lossy(&file[..end])).filter(|path| !path.is_empty())
}

/// The keyboard's page switch (as in Windows' property sheets): Ctrl+Tab and Ctrl+PageDown go to
/// the next page, Ctrl+Shift+Tab and Ctrl+PageUp to the previous one, wherever the focus is in the
/// dialog (Tab itself moves through the list, the page's fields, the status line and Close). True
/// when `message` was such a key (then it is not handled further). Called by the message loop,
/// outside the UI's borrow.
pub fn page_key(message: &MSG) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_NEXT, VK_PRIOR, VK_SHIFT, VK_TAB,
    };
    let dialog = current();
    if dialog.is_null() || (message.message != WM_KEYDOWN && message.message != WM_SYSKEYDOWN) {
        return false;
    }
    // SAFETY: questions about our own windows and the keyboard state of this thread.
    let (ours, control, shift) = unsafe {
        (
            message.hwnd == dialog || IsChild(dialog, message.hwnd) != 0,
            GetKeyState(i32::from(VK_CONTROL)) < 0,
            GetKeyState(i32::from(VK_SHIFT)) < 0,
        )
    };
    // UAT-11-B2: once the key has done its work (Tab, Shift+Tab, a mnemonic, an arrow), the
    // control with the focus is scrolled into view (`reveal_focus`, after this message).
    if ours {
        // SAFETY: a message to our own dialog, handled by its procedure.
        unsafe { PostMessageW(dialog, WM_REVEAL_FOCUS, 0, 0) };
    }
    if message.message != WM_KEYDOWN {
        return false;
    }
    let key = message.wParam as u16;
    let forward = match key {
        k if k == VK_TAB => !shift,
        k if k == VK_NEXT => true,
        k if k == VK_PRIOR => false,
        _ => return false,
    };
    // Self-test (R2-05): a posted key carries no keyboard state, so the test says Ctrl is held for
    // its next page key (armed only in a self-test run; never otherwise).
    if !ours || !(control || fault::take(Fault::PageKeyCtrlHeld)) {
        return false;
    }
    turn_page(forward);
    true
}

/// Shows the next (or previous) page, as a click on its tab would.
fn turn_page(forward: bool) {
    let Some((tab, page, locked)) =
        with_gui(|gui| (gui.tab, gui.page, gui.admin_operation_locked()))
    else {
        return;
    };
    if locked {
        PAGE_TURNS_REFUSED.fetch_add(1, Ordering::SeqCst);
        return;
    }
    // SAFETY: a message to our own tab control (it sends no notification for it).
    unsafe { SendMessageW(tab, TCM_SETCURSEL, next_page(page, TABS.len(), forward), 0) };
    on_page_change();
    // A focus left on a field of the page just hidden goes to the first field of the page shown
    // (the control Tab reaches after the list), never stays on a hidden one.
    let Some((dialog, list)) = with_gui(|gui| (gui.dialog, gui.list)) else {
        return;
    };
    // SAFETY: questions about, and the focus within, our own dialog.
    unsafe {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        if IsChild(tab, GetFocus()) != 0 {
            let first = GetNextDlgTabItem(dialog, list, 0);
            if !first.is_null() {
                SendMessageW(dialog, WM_NEXTDLGCTL, first as WPARAM, 1);
            }
        }
    }
}

/// The page after (or before) `page` of `count`, round the end.
fn next_page(page: usize, count: usize, forward: bool) -> usize {
    let count = count.max(1);
    if forward {
        (page + 1) % count
    } else {
        (page % count + count - 1) % count
    }
}

/// Whether a page change the tab control asks for (`TCN_SELCHANGING`: a click on a tab, its own
/// keys) is refused: while an administration operation is locked, and when the dialog's state
/// cannot be read (fail closed).
fn page_change_refused() -> bool {
    let refused = with_gui(|gui| gui.admin_operation_locked()) != Some(false);
    if refused {
        PAGE_CHANGES_REFUSED.fetch_add(1, Ordering::SeqCst);
    }
    refused
}

/// The user chose another page.
fn on_page_change() {
    let Some(tab) = with_gui(|gui| gui.tab) else {
        return;
    };
    // SAFETY: a query to our own tab control.
    let page = unsafe { SendMessageW(tab, TCM_GETCURSEL, 0, 0) };
    let plan = with_gui(|gui| {
        if gui.admin_operation_locked() {
            PAGE_CHANGES_REFUSED.fetch_add(1, Ordering::SeqCst);
            return (Plan::default(), Some(gui.page));
        }
        if let Ok(page) = usize::try_from(page) {
            if page < TABS.len() {
                // UAT-11-B2: a page shown starts at its top (no scroll of another page's).
                if gui.page != page {
                    gui.scroll = 0;
                    gui.wheel_carry = 0;
                }
                gui.page = page;
            }
        }
        PAGE_CHANGES_DONE.fetch_add(1, Ordering::SeqCst);
        (
            Plan {
                shows: gui.changed_visibility(),
                ..Plan::default()
            },
            None,
        )
    });
    if let Some((plan, restore)) = plan {
        if let Some(page) = restore {
            // A direct tab-control notification is refused too; the enabled state is only a hint.
            unsafe { SendMessageW(tab, TCM_SETCURSEL, page, 0) };
        } else {
            clear_connect();
            run(plan);
            // UAT-11-B2: the page shown gets its own scroll bar (its height, not the last page's).
            if let Some(dialog) = with_gui(|gui| gui.dialog) {
                relayout(dialog);
            }
        }
    }
}

// Window and control styles (the template's and `CreateWindowExW`'s).
const WS_POPUP: u32 = 0x8000_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const WS_EX_CONTROLPARENT: u32 = 0x0001_0000;
const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
const SS_NOPREFIX: u32 = 0x80;
const SS_ENDELLIPSIS: u32 = 0x4000;
const ES_AUTOHSCROLL: u32 = 0x80;
const ES_READONLY: u32 = 0x800;
const ES_MULTILINE: u32 = 0x4;
const ES_AUTOVSCROLL: u32 = 0x40;
const ES_WANTRETURN: u32 = 0x1000;
const WS_VSCROLL: u32 = 0x0020_0000;
const BS_PUSHBUTTON: u32 = 0;
const BS_AUTOCHECKBOX: u32 = 0x3;
const LVS_REPORT: u32 = 0x1;
const LVS_SINGLESEL: u32 = 0x4;
const LVS_SHOWSELALWAYS: u32 = 0x8;
const LVS_NOSORTHEADER: u32 = 0x8000;
const LVS_EX_FULLROWSELECT: usize = 0x20;
const LVS_EX_LABELTIP: usize = 0x4000;
const LVS_EX_DOUBLEBUFFER: usize = 0x1_0000;
/// The dialog: resizable, with the system menu's close, minimize and maximize; hidden until it is
/// laid out and placed (`show`).
pub const DIALOG_STYLE: u32 = WS_POPUP
    | WS_CAPTION
    | WS_SYSMENU
    | WS_THICKFRAME
    | WS_MINIMIZEBOX
    | WS_MAXIMIZEBOX
    | WS_CLIPCHILDREN;
pub const DIALOG_EX_STYLE: u32 = WS_EX_APPWINDOW | WS_EX_CONTROLPARENT;

/// The functions of newer Windows 10 releases, looked up at run time: without them (an early
/// Windows 10, or a process that is not DPI aware) the system DPI and the classic calls are used.
mod api {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    type Found = unsafe extern "system" fn() -> isize;

    fn user32(name: &[u8]) -> Option<Found> {
        let module: Vec<u16> = "user32.dll".encode_utf16().chain([0]).collect();
        // SAFETY: user32 is loaded in every GUI process; `name` is NUL-terminated.
        unsafe {
            let user32 = GetModuleHandleW(module.as_ptr());
            if user32.is_null() {
                return None;
            }
            GetProcAddress(user32, name.as_ptr())
        }
    }

    pub fn dpi_for_window(hwnd: HWND) -> Option<u32> {
        let found = user32(b"GetDpiForWindow\0")?;
        // SAFETY: the documented signature of GetDpiForWindow (Windows 10 1607).
        let call: unsafe extern "system" fn(HWND) -> u32 =
            unsafe { std::mem::transmute::<Found, _>(found) };
        // SAFETY: as documented; a null or foreign window gives 0.
        let dpi = unsafe { call(hwnd) };
        (dpi != 0).then_some(dpi)
    }

    pub fn system_metric_for_dpi(index: i32, dpi: u32) -> Option<i32> {
        let found = user32(b"GetSystemMetricsForDpi\0")?;
        // SAFETY: the documented signature of GetSystemMetricsForDpi (Windows 10 1607).
        let call: unsafe extern "system" fn(i32, u32) -> i32 =
            unsafe { std::mem::transmute::<Found, _>(found) };
        // SAFETY: as documented; an unknown index gives 0.
        let value = unsafe { call(index, dpi) };
        (value > 0).then_some(value)
    }

    pub fn nonclient_metrics_for_dpi(
        metrics: *mut core::ffi::c_void,
        size: u32,
        dpi: u32,
    ) -> Option<bool> {
        let found = user32(b"SystemParametersInfoForDpi\0")?;
        // SAFETY: the documented signature of SystemParametersInfoForDpi (Windows 10 1607).
        let call: unsafe extern "system" fn(u32, u32, *mut core::ffi::c_void, u32, u32) -> i32 =
            unsafe { std::mem::transmute::<Found, _>(found) };
        const SPI_GETNONCLIENTMETRICS: u32 = 0x29;
        // SAFETY: `metrics` is a NONCLIENTMETRICSW of `size` bytes, as the caller made it.
        Some(unsafe { call(SPI_GETNONCLIENTMETRICS, size, metrics, 0, dpi) } != 0)
    }

    pub fn adjust_for_dpi(rect: &mut RECT, style: u32, ex_style: u32, dpi: u32) -> Option<bool> {
        let found = user32(b"AdjustWindowRectExForDpi\0")?;
        // SAFETY: the documented signature of AdjustWindowRectExForDpi (Windows 10 1607).
        let call: unsafe extern "system" fn(*mut RECT, u32, i32, u32, u32) -> i32 =
            unsafe { std::mem::transmute::<Found, _>(found) };
        // SAFETY: a rectangle of the caller's.
        Some(unsafe { call(rect, style, 0, ex_style, dpi) } != 0)
    }

    /// Whether the calling thread is Per-Monitor V2 DPI aware (Windows 10 1607 and later).
    pub fn per_monitor_v2() -> Option<bool> {
        let get = user32(b"GetThreadDpiAwarenessContext\0")?;
        let equal = user32(b"AreDpiAwarenessContextsEqual\0")?;
        // SAFETY: the documented signatures; a DPI_AWARENESS_CONTEXT is a pseudo handle.
        unsafe {
            // `get` is already `fn() -> isize`: its result is the context.
            let equal: unsafe extern "system" fn(isize, isize) -> i32 =
                std::mem::transmute::<Found, _>(equal);
            const PER_MONITOR_AWARE_V2: isize = -4;
            Some(equal(get(), PER_MONITOR_AWARE_V2) != 0)
        }
    }

    /// The dialog manager does not scale this window by itself (it is laid out here, for its DPI).
    pub fn no_dialog_dpi_scaling(dialog: HWND) {
        if let Some(found) = user32(b"SetDialogDpiChangeBehavior\0") {
            // SAFETY: the documented signature of SetDialogDpiChangeBehavior (Windows 10 1703).
            let call: unsafe extern "system" fn(HWND, i32, i32) -> i32 =
                unsafe { std::mem::transmute::<Found, _>(found) };
            const DDC_DISABLE_ALL: i32 = 0x1 | 0x2 | 0x4;
            // SAFETY: our own dialog.
            unsafe { call(dialog, DDC_DISABLE_ALL, DDC_DISABLE_ALL) };
        }
    }
}

/// The window's DPI: its own (Per-Monitor V2), else its screen's; never one no monitor reports.
fn window_dpi(hwnd: HWND) -> u32 {
    if let Some(dpi) = api::dpi_for_window(hwnd) {
        return layout::sane_dpi(dpi);
    }
    // SAFETY: the window's DC (the screen's for null), released at once; none: 96 (`sane_dpi`).
    let dpi = unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            0
        } else {
            let dpi = GetDeviceCaps(dc, LOGPIXELSY as i32);
            ReleaseDC(hwnd, dc);
            dpi
        }
    };
    layout::sane_dpi(u32::try_from(dpi).unwrap_or(0))
}

/// The work area of the monitor `hwnd` is on (or the nearest one); `None` when Windows cannot say.
fn work_area(hwnd: HWND) -> Option<Rect> {
    // SAFETY: a zeroed MONITORINFO with its size, filled by Windows.
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        (!monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0).then(|| {
            let area = info.rcWork;
            Rect::new(
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
            )
        })
    }
}

/// The lines `text` needs at `width` as a static wraps it (a label, a header's title: UAT-11-B1),
/// or `None` when it could not be measured (no width, no line height, no DC, or nothing drawn).
/// The notes, the confirmation's among them, are counted by their edits (`edit_lines`).
fn measured_lines(
    hwnd: HWND,
    font: HFONT,
    text: &str,
    width: i32,
    line_px: i32,
    least: u8,
) -> Option<u8> {
    if width <= 0 || line_px <= 0 {
        return None;
    }
    if text.is_empty() {
        return Some(least);
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the window's DC with the font selected and put back, released at once; the text
    // and the rectangle live for the call.
    let height = unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return None;
        }
        let before = SelectObject(dc, font as _);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        let height = DrawTextW(
            dc,
            units.as_ptr(),
            units.len() as i32,
            &mut rect,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EXPANDTABS,
        );
        SelectObject(dc, before);
        ReleaseDC(hwnd, dc);
        height
    };
    if height <= 0 {
        return None;
    }
    let lines = (height + line_px - 1) / line_px;
    Some(u8::try_from(lines).unwrap_or(u8::MAX).max(least))
}

/// The system's message font for `dpi`, or the stock GUI font when none can be made.
fn make_font(dpi: u32) -> Font {
    // SAFETY: a zeroed NONCLIENTMETRICSW with its size, filled by Windows; the font is ours.
    unsafe {
        let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
        let size = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        metrics.cbSize = size;
        let pointer = &mut metrics as *mut NONCLIENTMETRICSW as *mut c_void;
        let read = match api::nonclient_metrics_for_dpi(pointer, size, dpi) {
            Some(read) => read,
            None => {
                let read = SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, size, pointer, 0) != 0;
                // The system DPI's font, scaled to the window's DPI.
                let system = i64::from(window_dpi(std::ptr::null_mut()));
                let height = i64::from(metrics.lfMessageFont.lfHeight) * i64::from(dpi);
                metrics.lfMessageFont.lfHeight = (height / system.max(1)) as i32;
                read
            }
        };
        if read && !fault::take(Fault::FontCreateFail) {
            let handle = CreateFontIndirectW(&metrics.lfMessageFont);
            if !handle.is_null() {
                FONTS_OWNED.fetch_add(1, Ordering::SeqCst);
                return Font {
                    handle,
                    owned: true,
                };
            }
        }
        Font {
            handle: GetStockObject(DEFAULT_GUI_FONT) as HFONT,
            owned: false,
        }
    }
}

fn free_font(font: Font) {
    if font.owned {
        // SAFETY: a font this module made, no longer used by any control.
        let deleted = unsafe { DeleteObject(font.handle as _) } != 0;
        // UAT11-03: counted as gone only once Windows deleted it; a font it could not delete stays
        // counted (the self-test's count of fonts left then shows it), never taken as freed.
        if deleted {
            FONTS_OWNED.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// The height of a line of `font` on `hwnd`'s screen (its ascent, descent and leading).
fn line_height(hwnd: HWND, font: &Font, dpi: u32) -> i32 {
    // SAFETY: the window's DC, with the font selected and put back, released at once.
    let height = unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            0
        } else {
            let before = SelectObject(dc, font.handle as _);
            let mut metrics: TEXTMETRICW = std::mem::zeroed();
            let height = if GetTextMetricsW(dc, &mut metrics) != 0 {
                metrics.tmHeight + metrics.tmExternalLeading
            } else {
                0
            };
            SelectObject(dc, before);
            ReleaseDC(hwnd, dc);
            height
        }
    };
    if height > 0 {
        height
    } else {
        layout::scale(16, dpi)
    }
}

/// The window size for a client area of `client` at `dpi`.
fn window_size(dpi: u32, client: (i32, i32)) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: client.0,
        bottom: client.1,
    };
    if api::adjust_for_dpi(&mut rect, DIALOG_STYLE, DIALOG_EX_STYLE, dpi).is_none() {
        // SAFETY: a rectangle of ours, adjusted for the dialog's styles.
        unsafe { AdjustWindowRectEx(&mut rect, DIALOG_STYLE, 0, DIALOG_EX_STYLE) };
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Makes a child control. Null when it could not be made.
fn child(parent: HWND, class: *const u16, text: &str, style: u32, ex_style: u32, id: i32) -> HWND {
    if fault::take(Fault::ControlCreateFail) {
        return std::ptr::null_mut();
    }
    let text = wide(text);
    // SAFETY: a child of our own window, on its thread; the strings live for the call.
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            text.as_ptr(),
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            parent,
            id as isize as _,
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    }
}

/// Makes the window's controls (`make_controls`) and its state, and gives every control the font.
/// Err when a control could not be made (then nothing is kept and the font is freed).
fn build(dialog: HWND, lang: Lang) -> Result<(), ()> {
    // A state left by an earlier window (never expected): its font goes first.
    if let Some(old) = GUI.with(|gui| gui.try_borrow_mut().ok().and_then(|mut gui| gui.take())) {
        free_font(old.font);
    }
    api::no_dialog_dpi_scaling(dialog);
    let dpi = window_dpi(dialog);
    let font = make_font(dpi);
    let line_px = line_height(dialog, &font, dpi);
    let Some(made) = make_controls(dialog, lang) else {
        free_font(font);
        return Err(());
    };
    let gui = Gui {
        dialog,
        lang,
        dpi,
        line_px,
        font,
        list_label: made.list_label,
        list: made.list,
        add: made.add,
        discard: made.discard,
        recover: made.recover,
        tab: made.tab,
        notice: made.notice,
        status: made.status,
        ok: made.ok,
        close: made.close,
        apply: made.apply,
        empty: made.empty,
        pages: made.pages,
        editors: made.editors,
        texts: HashMap::new(),
        visible: HashMap::new(),
        enabled: HashMap::new(),
        checks: HashMap::new(),
        version: 0,
        snapshot: None,
        rows: Vec::new(),
        selected: None,
        selected_row: None,
        selection_epoch: 0,
        page: 0,
        draft: None,
        writable: Writable::Reading,
        saving: None,
        track: model::SaveTrack::default(),
        unknown: None,
        message: None,
        discard_armed: false,
        confirm: None,
        regeneration_context: None,
        confirm_fits: false,
        confirm_measured: None,
        admin_requesting: false,
        admin_requesting_change: false,
        admin_ack_seen: 0,
        laid_out_confirming: false,
        placed_tab: None,
        placed: HashMap::new(),
        pages_host: made.pages_host,
        scroll: 0,
        view_h: 0,
        content_h: 0,
        wheel_carry: 0,
        confirm_span: None,
        revealed: 0,
        shown_rects: Vec::new(),
        page_widths: Vec::new(),
    };
    let (font_handle, controls) = (gui.font.handle, gui.controls());
    GUI.with(|slot| *slot.borrow_mut() = Some(gui));
    LAID_OUT_DPI.store(dpi, Ordering::SeqCst);
    for control in controls {
        // SAFETY: our own control; the font outlives it (freed at the dialog's WM_NCDESTROY).
        unsafe { SendMessageW(control, WM_SETFONT, font_handle as WPARAM, 0) };
    }
    // Nothing can be edited before a snapshot says it can (the draft is made from it).
    if let Some(plan) = with_gui(|gui| Plan {
        shows: gui.changed_visibility(),
        enables: gui.changed_enables(),
        ..Plan::default()
    }) {
        run(plan);
    }
    // Still the dialog being made, alive (review round 1, S2C3-07): otherwise nothing is kept.
    if current() != dialog {
        if let Some(gui) = GUI.with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take())) {
            free_font(gui.font);
        }
        return Err(());
    }
    Ok(())
}

/// The controls `make_controls` made.
struct Made {
    list_label: HWND,
    list: HWND,
    add: HWND,
    discard: HWND,
    recover: HWND,
    tab: HWND,
    pages_host: HWND,
    empty: HWND,
    pages: Vec<Vec<PageRow>>,
    editors: Vec<(HWND, Field)>,
    notice: HWND,
    status: HWND,
    ok: HWND,
    close: HWND,
    apply: HWND,
}

/// The tab control's subclass (Slice 2C-4): the pages' controls are its children, so their
/// notifications (an edit's change, a click on the check box or on Browse) come to it; they are
/// handed to the dialog (`data`), whose procedure decides. Removed when the tab control goes.
unsafe extern "system" fn tab_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> isize {
    match msg {
        WM_COMMAND => {
            // SAFETY: our own dialog (the tab control's parent, alive while its child is).
            unsafe { SendMessageW(data as HWND, WM_COMMAND, wparam, lparam) };
            0
        }
        // UAT-11-B2: the wheel over the row of tabs scrolls the page shown.
        WM_MOUSEWHEEL => {
            // SAFETY: a query about our own tab control's child, and a message to it.
            unsafe {
                let host = GetDlgItem(hwnd, ids::PAGES);
                if !host.is_null() {
                    SendMessageW(host, WM_MOUSEWHEEL, wparam, lparam);
                }
            }
            0
        }
        WM_NCDESTROY => {
            // SAFETY: our own subclass of this window, still alive during WM_NCDESTROY.
            unsafe { RemoveWindowSubclass(hwnd, Some(tab_proc), TAB_SUBCLASS_ID) };
            // SAFETY: the next handler of the chain.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: the next handler of the chain (the tab control's own procedure).
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}

/// The id of the dialog's subclass of its tab control.
const TAB_SUBCLASS_ID: usize = 0x4D44;

/// UAT-11-B2: the class of the page area, the window inside the tab control's page area that holds
/// every page's controls and scrolls them (Windows' own vertical scroll bar). It is never
/// disabled (UAT-06-B2: a disabled parent would take the mouse from its controls), takes no focus
/// and no Tab stop of its own (`WS_EX_CONTROLPARENT`: Tab goes into its controls).
const PAGES_CLASS: &str = "Memocampus.SettingsPages";

/// Registers the page area's class once in the process (a second registration of the same class,
/// a later window's, is refused by Windows and is no failure).
fn pages_class() -> Vec<u16> {
    let name = wide(PAGES_CLASS);
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: a class of this module with a procedure of this module; the name is copied by
        // Windows; the brush is a system colour (never deleted).
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(pages_proc),
                hInstance: GetModuleHandleW(std::ptr::null()),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                // COLOR_BTNFACE + 1: the colour the pages' statics and read-only edits are drawn on.
                hbrBackground: (15 + 1) as _,
                lpszClassName: name.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&class);
        }
    });
    name
}

/// The page area's procedure: its controls' notifications go to the dialog (as the tab control's
/// subclass does, `tab_proc`); its scroll bar and the mouse wheel scroll the page shown.
unsafe extern "system" fn pages_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match msg {
        WM_COMMAND => {
            // SAFETY: the dialog this window is in (its root), alive while its child is.
            unsafe { SendMessageW(GetAncestor(hwnd, GA_ROOT), WM_COMMAND, wparam, lparam) };
            0
        }
        WM_VSCROLL => {
            let request = match (wparam & 0xFFFF) as i32 {
                SB_LINEUP => layout::ScrollRequest::LineUp,
                SB_LINEDOWN => layout::ScrollRequest::LineDown,
                SB_PAGEUP => layout::ScrollRequest::PageUp,
                SB_PAGEDOWN => layout::ScrollRequest::PageDown,
                SB_TOP => layout::ScrollRequest::Top,
                SB_BOTTOM => layout::ScrollRequest::Bottom,
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    // The 32-bit position (the message's own is 16 bits).
                    // SAFETY: a query about our own window's scroll bar into a struct of ours.
                    let mut info: SCROLLINFO = unsafe { std::mem::zeroed() };
                    info.cbSize = std::mem::size_of::<SCROLLINFO>() as u32;
                    info.fMask = SIF_TRACKPOS;
                    if unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) } == 0 {
                        return 0;
                    }
                    layout::ScrollRequest::To(info.nTrackPos)
                }
                _ => return 0,
            };
            scroll_page(request);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from(((wparam >> 16) & 0xFFFF) as u16 as i16);
            scroll_wheel(delta);
            0
        }
        // A multiline edit in a dialog tells its parent of Esc with WM_CLOSE: it is the dialog's
        // (as Cancel, `on_cancel`), never this window's own end (the default would destroy it,
        // and every page's control with it).
        WM_CLOSE => {
            // SAFETY: the dialog this window is in (its root), alive while its child is.
            unsafe { PostMessageW(GetAncestor(hwnd, GA_ROOT), WM_CLOSE, 0, 0) };
            0
        }
        // SAFETY: the default handling of a window of our class.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// UAT-11-B1/B2: a read-only edit of more lines (a note, a single row's value that wraps, the
/// applied Host names). A multiline edit asks a dialog for every key (`DLGC_WANTALLKEYS`): Tab,
/// Shift+Tab, Enter and Esc would stay in it and do nothing (nothing can be typed there), so they
/// are left to the dialog, as a one-line value leaves them (the arrows and the selection keys
/// stay the edit's, to read and select its text). With `WHEEL_TO_PAGE` as its data (one with no
/// scroll bar of its own), the wheel over it scrolls the page (it would take it and do nothing
/// with it); one with a scroll bar of its own keeps the wheel.
unsafe extern "system" fn wheel_to_page(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> isize {
    const DLGC_WANTTAB: isize = 0x2;
    const DLGC_WANTALLKEYS: isize = 0x4;
    match msg {
        WM_GETDLGCODE => {
            // SAFETY: the next handler of the chain (the edit's own procedure).
            let code = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            code & !(DLGC_WANTALLKEYS | DLGC_WANTTAB)
        }
        WM_MOUSEWHEEL if data == WHEEL_TO_PAGE => {
            // SAFETY: our own control's parent, the page area.
            unsafe { SendMessageW(GetParent(hwnd), WM_MOUSEWHEEL, wparam, lparam) };
            0
        }
        WM_NCDESTROY => {
            // SAFETY: our own subclass of this window, still alive during WM_NCDESTROY.
            unsafe { RemoveWindowSubclass(hwnd, Some(wheel_to_page), WHEEL_SUBCLASS_ID) };
            // SAFETY: the next handler of the chain.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: the next handler of the chain (the edit's own procedure).
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}

const WHEEL_SUBCLASS_ID: usize = 0x4D45;
/// `wheel_to_page`'s data for an edit with no scroll bar of its own.
const WHEEL_TO_PAGE: usize = 1;

/// Makes the window's controls, in their tab order: the list's label and the list, the tab control
/// with its pages' controls (their parent, so that they are drawn on it and Tab goes through them
/// inside it), the status line and Close. `None` when any could not be made (those made go with
/// the window).
fn make_controls(dialog: HWND, lang: Lang) -> Option<Made> {
    let made = |hwnd: HWND| (!hwnd.is_null()).then_some(hwnd);
    let statics = windows_sys::core::w!("STATIC");
    let edit = windows_sys::core::w!("EDIT");
    let button = windows_sys::core::w!("BUTTON");
    let label = |parent: HWND, text: &str, id: i32, extra: u32| {
        made(child(parent, statics, text, SS_NOPREFIX | extra, 0, id))
    };
    let value = |parent: HWND, id: i32, extra: u32| {
        made(child(
            parent,
            edit,
            "",
            WS_TABSTOP | ES_READONLY | ES_AUTOHSCROLL | extra,
            WS_EX_CLIENTEDGE,
            id,
        ))
    };
    // UAT-11-B1: a single row's read-only value: it wraps (no horizontal scrolling), as many lines
    // high as its text takes (`relayout`), so a long value (a path, a state's explanation) is
    // shown whole. A Tab stop, as the one-line value it replaces.
    let wrapping = |parent: HWND, id: i32| {
        made(child(
            parent,
            edit,
            "",
            WS_TABSTOP | ES_READONLY | ES_MULTILINE,
            WS_EX_CLIENTEDGE,
            id,
        ))
    };
    // Slice 2C-4: the draft's controls. A single line, or (the Host names) one per line: Enter
    // there starts a new line, never OK.
    let editable = |parent: HWND, id: i32, lines: bool| {
        let style = if lines {
            WS_TABSTOP | ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL | WS_VSCROLL
        } else {
            WS_TABSTOP | ES_AUTOHSCROLL
        };
        made(child(parent, edit, "", style, WS_EX_CLIENTEDGE, id))
    };
    let push = |parent: HWND, text: &str, id: i32| {
        made(child(
            parent,
            button,
            text,
            WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            0,
            id,
        ))
    };
    let mut editors: Vec<(HWND, Field)> = Vec::new();
    let list_label = label(
        dialog,
        &t(lang, Key::DialogInstances),
        ids::LIST_LABEL,
        WS_VISIBLE | SS_ENDELLIPSIS,
    )?;
    let list = made(child(
        dialog,
        WC_LISTVIEWW,
        "",
        WS_VISIBLE | WS_TABSTOP | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER,
        WS_EX_CLIENTEDGE,
        ids::LIST,
    ))?;
    let extended = LVS_EX_FULLROWSELECT | LVS_EX_LABELTIP | LVS_EX_DOUBLEBUFFER;
    // SAFETY: messages to our own list view, with columns that live for each call.
    unsafe {
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            extended,
            extended as LPARAM,
        );
        for (at, key) in [Key::DialogColumnName, Key::DialogColumnState]
            .into_iter()
            .enumerate()
        {
            let mut text = wide(&t(lang, key));
            let column = LVCOLUMNW {
                mask: 0x2 | 0x4 | 0x8, // LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM
                cx: 100,
                pszText: text.as_mut_ptr(),
                iSubItem: at as i32,
                ..Default::default()
            };
            if SendMessageW(list, LVM_INSERTCOLUMNW, at, &column as *const _ as LPARAM) < 0 {
                return None;
            }
        }
    }
    let tab = made(child(
        dialog,
        WC_TABCONTROLW,
        "",
        WS_VISIBLE | WS_TABSTOP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
        WS_EX_CONTROLPARENT,
        ids::TAB,
    ))?;
    for (at, (_, key)) in TABS.iter().enumerate() {
        let mut text = wide(&t(lang, *key));
        let item = TCITEMW {
            mask: 0x1, // TCIF_TEXT
            pszText: text.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: a message to our own tab control, with an item that lives for the call.
        if unsafe { SendMessageW(tab, TCM_INSERTITEMW, at, &item as *const _ as LPARAM) } < 0 {
            return None;
        }
    }
    // UAT-11-B2: the page area, inside the tab control's page area (placed by `relayout`), the
    // parent of every page's controls: it scrolls them when a page is taller than it.
    let class = pages_class();
    let host = made(child(
        tab,
        class.as_ptr(),
        "",
        WS_VISIBLE | WS_CLIPCHILDREN,
        WS_EX_CONTROLPARENT,
        ids::PAGES,
    ))?;
    // UAT-11-B1: a note, and a single row's read-only value, wrap (a long path, a word longer
    // than the line, too) and are as high as the lines they take (`relayout` counts them with the
    // control itself); the wheel over them scrolls the page.
    let wraps = |hwnd: HWND| {
        // SAFETY: a subclass of our own edit, on its thread; removed when it goes.
        unsafe { SetWindowSubclass(hwnd, Some(wheel_to_page), WHEEL_SUBCLASS_ID, WHEEL_TO_PAGE) };
        hwnd
    };
    let null: HWND = std::ptr::null_mut();
    let mut pages = Vec::with_capacity(TABS.len());
    for (page_at, (tab_kind, _)) in TABS.iter().enumerate() {
        let mut rows = Vec::new();
        for (row_at, row) in model::rows(*tab_kind).iter().enumerate() {
            let id = |part| ids::page(page_at, row_at, part);
            let text = row.label.map(|key| t(lang, key)).unwrap_or_default();
            let made_row = match row.kind {
                RowKind::Actions if page_at == CONNECT_PAGE => {
                    let make = |part, key| {
                        made(child(
                            host,
                            button,
                            &t(lang, key),
                            WS_TABSTOP | BS_PUSHBUTTON,
                            0,
                            id(part),
                        ))
                    };
                    PageRow {
                        label: make(0, Key::CopyConnectEndpoint)?,
                        values: [make(1, Key::ShowToken)?, make(2, Key::CopyConnectToken)?],
                        holds_values: false,
                        second_name: null,
                        edit: None,
                        button: make(4, Key::RegenerateToken)?,
                    }
                }
                RowKind::Actions => PageRow {
                    label: made(child(
                        host,
                        button,
                        &t(lang, Key::AdminRefresh),
                        WS_TABSTOP | BS_PUSHBUTTON,
                        0,
                        id(0),
                    ))?,
                    values: [
                        made(child(
                            host,
                            button,
                            &t(lang, Key::AdminGrant),
                            WS_TABSTOP | BS_PUSHBUTTON,
                            0,
                            id(1),
                        ))?,
                        made(child(
                            host,
                            button,
                            &t(lang, Key::AdminRevoke),
                            WS_TABSTOP | BS_PUSHBUTTON,
                            0,
                            id(2),
                        ))?,
                    ],
                    holds_values: false,
                    second_name: null,
                    edit: None,
                    button: made(child(
                        host,
                        button,
                        &t(lang, Key::DeleteInstance),
                        WS_TABSTOP | BS_PUSHBUTTON,
                        0,
                        id(4),
                    ))?,
                },
                RowKind::Header => PageRow {
                    label: null,
                    values: [
                        label(
                            host,
                            &t(lang, row.label.unwrap_or(Key::DialogColumnSaved)),
                            id(1),
                            0,
                        )?,
                        label(host, &t(lang, Key::DialogColumnApplied), id(2), 0)?,
                    ],
                    holds_values: false,
                    second_name: null,
                    edit: None,
                    button: null,
                },
                // The server's start with the tray: a check box, named by its own text (its
                // row's label is left empty, so it is not said twice).
                RowKind::Single if row.edit == Some(Field::ServerAutostart) => {
                    let caption = label(host, "", id(0), SS_ENDELLIPSIS)?;
                    let check = made(child(
                        host,
                        button,
                        &text,
                        WS_TABSTOP | BS_AUTOCHECKBOX,
                        0,
                        id(1),
                    ))?;
                    editors.push((check, Field::ServerAutostart));
                    PageRow {
                        label: caption,
                        values: [check, null],
                        holds_values: true,
                        second_name: null,
                        edit: row.edit,
                        button: null,
                    }
                }
                RowKind::Single => PageRow {
                    label: label(host, &text, id(0), 0)?,
                    values: [wraps(wrapping(host, id(1))?), null],
                    holds_values: true,
                    second_name: null,
                    edit: None,
                    button: null,
                },
                RowKind::Dual | RowKind::DualButton | RowKind::TallDual(_) => {
                    // In this order: the label names the first value (the draft's, or the saved
                    // one), the first control after it; the second value gets its own name, a
                    // static of no size just before it; then the row's button.
                    let lines = matches!(row.kind, RowKind::TallDual(_));
                    let caption = label(host, &text, id(0), 0)?;
                    let first = match row.edit {
                        Some(field) => {
                            let control = editable(host, id(1), lines)?;
                            editors.push((control, field));
                            control
                        }
                        None => value(host, id(1), 0)?,
                    };
                    let applied_name = fill(lang, Key::DialogAppliedOf, &[("field", &text)]);
                    let second_name = label(host, &applied_name, id(3), 0)?;
                    let second = value(
                        host,
                        id(2),
                        if lines {
                            ES_MULTILINE | ES_AUTOVSCROLL | WS_VSCROLL
                        } else {
                            0
                        },
                    )?;
                    if lines {
                        // The applied Host names: read only, of more lines, with a scroll bar of
                        // its own (it keeps the wheel): Tab goes on from it (`wheel_to_page`).
                        // SAFETY: a subclass of our own edit, on its thread; removed when it goes.
                        unsafe {
                            SetWindowSubclass(second, Some(wheel_to_page), WHEEL_SUBCLASS_ID, 0)
                        };
                    }
                    let row_button = if row.kind == RowKind::DualButton {
                        made(child(
                            host,
                            button,
                            &t(lang, Key::DialogBrowse),
                            WS_TABSTOP | BS_PUSHBUTTON,
                            0,
                            id(4),
                        ))?
                    } else {
                        null
                    };
                    PageRow {
                        label: caption,
                        values: [first, second],
                        holds_values: true,
                        second_name,
                        edit: row.edit,
                        button: row_button,
                    }
                }
                RowKind::Note(_) => PageRow {
                    label: wraps(made(child(
                        host,
                        edit,
                        &text,
                        ES_READONLY | ES_MULTILINE,
                        0,
                        id(0),
                    ))?),
                    values: [null, null],
                    holds_values: false,
                    second_name: null,
                    edit: None,
                    button: null,
                },
            };
            rows.push(made_row);
        }
        pages.push(rows);
    }
    let empty = label(host, "", ids::EMPTY, 0)?;
    // In the tab order after the pages (Tab goes from the list into the page shown): Add and the
    // taking back (under the list), the draft's line, the status line, OK, Cancel and Apply.
    let add = push(dialog, &t(lang, Key::DialogAdd), ids::ADD)?;
    let discard = push(dialog, &t(lang, Key::DialogDiscardNew), ids::DISCARD)?;
    let recover = push(dialog, &t(lang, Key::OrphanRecover), ids::RECOVER)?;
    let notice = value(dialog, ids::NOTICE, WS_VISIBLE)?;
    let status = value(dialog, ids::STATUS, WS_VISIBLE)?;
    let ok = push(dialog, &t(lang, Key::DialogOk), ids::OK)?;
    let close = push(dialog, &t(lang, Key::DialogCancel), ids::CLOSE)?;
    let apply = push(dialog, &t(lang, Key::DialogApply), ids::APPLY)?;
    // SAFETY: a subclass of our own tab control, on its thread; removed when it goes (`tab_proc`).
    if unsafe { SetWindowSubclass(tab, Some(tab_proc), TAB_SUBCLASS_ID, dialog as usize) } == 0 {
        return None; // without it no edit would reach the draft
    }
    Some(Made {
        list_label,
        list,
        add,
        discard,
        recover,
        tab,
        pages_host: host,
        empty,
        pages,
        editors,
        notice,
        status,
        ok,
        close,
        apply,
    })
}

fn move_to(hwnd: HWND, rect: Rect) {
    // SAFETY: one of our own controls.
    unsafe { MoveWindow(hwnd, rect.x, rect.y, rect.w, rect.h, 1) };
}

/// Lays every control out for the window's client area and DPI now (`dialog_layout`).
///
/// UAT-11-B1/B2: the frame (the list, the tab control, the bottom lines) is laid out for the
/// client area as before; the pages' controls are laid out in the page area (`PAGES`) for its
/// width only, each row as high as its texts need (measured: a label or a header's title that
/// wraps, a note and a single row's read-only value counted in lines by the edit itself), and the
/// page shown scrolls when it is taller than the area (Windows' own scroll bar, shown only then;
/// the width it takes is taken from the page's).
fn relayout(dialog: HWND) {
    RELAYOUT_POSTED.with(|posted| posted.set(false));
    let Some((dpi, line_px, frame_controls, tab, list, host)) = with_gui(|gui| {
        (
            gui.dpi,
            gui.line_px,
            [
                gui.list_label,
                gui.list,
                gui.add,
                gui.discard,
                gui.recover,
                gui.tab,
                gui.notice,
                gui.status,
                gui.ok,
                gui.close,
                gui.apply,
            ],
            gui.tab,
            gui.list,
            gui.pages_host,
        )
    }) else {
        return;
    };
    let mut client = RECT::default();
    // SAFETY: our own window.
    unsafe { GetClientRect(dialog, &mut client) };
    let frame = layout::frame(client.right, client.bottom, dpi, line_px);
    for (hwnd, rect) in frame_controls.into_iter().zip([
        frame.list_label,
        frame.list,
        frame.add,
        frame.discard,
        frame.recover,
        frame.tab,
        frame.notice,
        frame.status,
        frame.ok,
        frame.close,
        frame.apply,
    ]) {
        move_to(hwnd, rect);
    }
    // The page area of the tab control, in its own client coordinates: the page area's place.
    let mut area = RECT {
        left: 0,
        top: 0,
        right: frame.tab.w,
        bottom: frame.tab.h,
    };
    // SAFETY: a query to our own tab control with a rectangle of ours.
    unsafe { SendMessageW(tab, TCM_ADJUSTRECT, 0, &mut area as *mut RECT as LPARAM) };
    let display = Rect::new(
        area.left,
        area.top,
        area.right - area.left,
        area.bottom - area.top,
    );
    move_to(host, display);
    let view_h = display.h;
    let Some(state) = with_gui(|gui| LayoutState {
        font: gui.font.handle,
        admin_note: gui.admin_confirmation_text(),
        regenerate: gui.regeneration_context.is_some(),
        confirming: gui.confirm.is_some(),
        was_confirming: gui.laid_out_confirming,
        has_selection: gui.has_selection(),
        page: gui.page,
        scroll: gui.scroll,
        widths: gui.page_widths.clone(),
        pages: gui
            .pages
            .iter()
            .map(|rows| {
                rows.iter()
                    .map(|row| (row.label, row.values, row.edit))
                    .collect()
            })
            .collect(),
    }) else {
        return;
    };
    // R2-01: the confirmation's note is measured with the text it is to show (put on it now, as
    // the plan would: the notice of this change is ours and ignored), never with what it showed.
    let confirmation_page = if state.regenerate {
        CONNECT_PAGE
    } else {
        ACCESS_PAGE
    };
    let (action_row, note_row) = if state.regenerate {
        (CONNECT_ACTIONS, CONNECT_CONFIRM_NOTE)
    } else {
        (ADMIN_ACTIONS_ROW, ADMIN_NOTE_ROW)
    };
    let confirm_note = state
        .pages
        .get(confirmation_page)
        .and_then(|rows| rows.get(note_row))
        .map(|row| row.0)
        .filter(|hwnd| !hwnd.is_null());
    if let Some(note) = confirm_note {
        if window_text(note) != state.admin_note {
            let text = wide(&state.admin_note);
            let ours = Ours::hold();
            // SAFETY: our own control; the text lives for the call.
            unsafe { SetWindowTextW(note, text.as_ptr()) };
            drop(ours);
            with_gui(|gui| {
                gui.texts.insert(note as usize, state.admin_note.clone());
            });
        }
    }
    let measure = |page_at: usize, width: i32| {
        measure_page(
            dialog,
            &state,
            page_at,
            width,
            dpi,
            line_px,
            (page_at == confirmation_page).then_some(note_row),
        )
    };
    let bar = scroll_bar_width(dpi);
    // Each page at the area's whole width, or at the width its scroll bar leaves when it is taller
    // than the area (with an instance shown). Measured first at the width it had (as it is shown
    // now: in a steady state nothing is resized, so nothing flickers), again only when that width
    // turns out to be the other one.
    let (whole_w, narrow_w) = (display.w, (display.w - bar).max(0));
    let mut laid: Vec<MeasuredPage> = (0..state.pages.len())
        .map(|page_at| {
            let narrow_before = state.widths.get(page_at) == Some(&narrow_w) && narrow_w < whole_w;
            let first = measure(page_at, if narrow_before { narrow_w } else { whole_w });
            let scrolls = state.has_selection && layout::needs_scroll(first.content, view_h);
            match (narrow_before, scrolls) {
                (false, true) => measure(page_at, narrow_w),
                (true, false) => {
                    let whole = measure(page_at, whole_w);
                    if state.has_selection && layout::needs_scroll(whole.content, view_h) {
                        first
                    } else {
                        whole
                    }
                }
                _ => first,
            }
        })
        .collect();
    let current = state.page.min(laid.len().saturating_sub(1));
    let content_of = |page: &MeasuredPage| if state.has_selection { page.content } else { 0 };
    let mut content = laid.get(current).map_or(0, content_of);
    let mut scroll = layout::clamp_scroll(state.scroll, content, view_h);
    set_scroll_bar(host, content, view_h, scroll);
    // The scroll bar Windows shows (or hides) takes the width it takes: the page shown is laid out
    // for the width really left (once; a page measured narrower than it can be is only shorter).
    let mut inside = RECT::default();
    // SAFETY: our own page area.
    unsafe { GetClientRect(host, &mut inside) };
    if let Some(page) = laid.get(current) {
        if inside.right > 0 && inside.right != page.width {
            laid[current] = measure(current, inside.right);
            content = laid.get(current).map_or(0, content_of);
            scroll = layout::clamp_scroll(scroll, content, view_h);
            set_scroll_bar(host, content, view_h, scroll);
        }
    }
    // The confirmation: what it must show at once, whether that fits the area, and (as it starts)
    // the scroll that shows it.
    // The self-test's stand-in for a note longer than this window shows (`reserve_confirm_room`):
    // the room it reserves is taken from the height the confirmation must fit. Always 0 outside a
    // self-test run.
    let reserve = if fault::enabled() {
        CONFIRM_RESERVE.load(Ordering::SeqCst).max(0)
    } else {
        0
    };
    let mut span = None;
    let mut access_fits = false;
    if let Some(page) = laid.get(confirmation_page) {
        let rects = layout::page_fitted(
            Rect::new(0, 0, page.width, view_h),
            dpi,
            line_px,
            &page.kinds,
            &page.fits,
        );
        span = layout::confirm_span(&rects, action_row, note_row);
        if let Some((top, bottom)) = span {
            CONFIRM_ROOM.store(view_h - (bottom - top), Ordering::SeqCst);
        }
        access_fits = layout::confirm_fits(
            Rect::new(0, 0, page.width, view_h - reserve),
            dpi,
            line_px,
            &page.kinds,
            &page.fits,
            action_row,
            note_row,
            page.note_measured,
        );
    }
    if state.confirming && !state.was_confirming && current == confirmation_page {
        if let Some((top, bottom)) = span {
            scroll = layout::reveal(scroll, view_h, top, bottom, content);
            set_scroll_bar(host, content, view_h, scroll);
        }
    }
    let moves = with_gui(|gui| {
        gui.scroll = scroll;
        gui.view_h = view_h;
        gui.content_h = content;
        publish_scroll(scroll, view_h, content);
        gui.confirm_span = if state.confirming { span } else { None };
        gui.page_widths = laid.iter().map(|page| page.width).collect();
        let mut moves: Vec<(HWND, Rect)> = Vec::new();
        let mut shown: Vec<(HWND, Rect)> = Vec::new();
        for (at, page) in laid.iter().enumerate() {
            let rects = layout::page_fitted(
                Rect::new(0, 0, page.width, view_h),
                gui.dpi,
                gui.line_px,
                &page.kinds,
                &page.fits,
            );
            let offset = if at == current { -scroll } else { 0 };
            let mut place = |hwnd: HWND, rect: Rect| {
                if at == current {
                    shown.push((hwnd, rect));
                }
                moves.push((hwnd, Rect::new(rect.x, rect.y + offset, rect.w, rect.h)));
            };
            for (row, rect) in gui.pages[at].iter().zip(rects) {
                if !row.label.is_null() {
                    place(row.label, rect.label);
                }
                for (hwnd, place_at) in row.values.iter().zip(rect.values) {
                    if let (false, Some(place_at)) = (hwnd.is_null(), place_at) {
                        place(*hwnd, place_at);
                    }
                }
                if let (false, Some(place_at)) = (row.button.is_null(), rect.button) {
                    place(row.button, place_at);
                }
            }
        }
        gui.shown_rects = shown;
        let pad = layout::scale(layout::PAGE_PADDING, gui.dpi);
        moves.push((
            gui.empty,
            Rect::new(pad, pad, display.w - 2 * pad, display.h - 2 * pad),
        ));
        // UAT-06-B2: whether this layout follows a confirmation shown or left (its page's texts,
        // shown controls and enabled states all changed just before), or moved any of the pages'
        // controls while the tab control stayed where it was. A resize moves the tab control too
        // and is not counted here.
        let confirming = gui.confirm.is_some();
        let confirmation_changed = confirming != gui.laid_out_confirming;
        gui.laid_out_confirming = confirming;
        let tab_same = gui.placed_tab == Some(frame.tab);
        let mut pages_moved = false;
        for (hwnd, rect) in &moves {
            pages_moved |= gui.placed.insert(*hwnd as usize, *rect) != Some(*rect);
        }
        gui.placed_tab = Some(frame.tab);
        (moves, confirmation_changed || (tab_same && pages_moved))
    })
    .unwrap_or_default();
    let (moves, repaint) = moves;
    for (hwnd, rect) in moves {
        move_to(hwnd, rect);
    }
    // R2-01, checked once more where it is shown: the note placed shows every line of its text
    // (the edit's own count, at its own size), else the confirmation is not carried out.
    let access_fits = access_fits
        && confirm_note.is_some_and(|note| {
            !state.confirming || (window_text(note) == state.admin_note && shows_whole(note))
        });
    if let Some(plan) = with_gui(|gui| {
        let confirming = gui.confirm.is_some();
        // A confirmation's fit is only ever what was measured just now, for the note measured
        // (`admin_note`, read with this layout); without a confirmation nothing is measured.
        let fits = !confirming || access_fits;
        let measured = (confirming && fits).then(|| state.admin_note.clone());
        let resize_hint = t(gui.lang, Key::AdminConfirmResize);
        let changed = gui.confirm_fits != fits
            || gui.confirm_measured != measured
            || (!fits && gui.message.as_deref() != Some(resize_hint.as_str()))
            || (fits && gui.message.as_deref() == Some(resize_hint.as_str()));
        gui.confirm_fits = fits;
        gui.confirm_measured = measured;
        if !fits {
            gui.message = Some(resize_hint.clone());
        } else if gui.message.as_deref() == Some(resize_hint.as_str()) {
            gui.message = None;
        }
        if changed {
            let mut plan = Plan::default();
            gui.refresh_plan(&mut plan);
            Some(plan)
        } else {
            None
        }
    })
    .flatten()
    {
        run(plan);
    }
    // UAT-06-B2: the page's controls changed one by one (texts, shown or hidden, enabled, moved),
    // each repainting only itself, and what was under or around them can stay on the screen (old
    // text, cut letters, stale edges until the window is painted again: a minimize and restore
    // shows it right). Once all is in place, the tab control and everything in it is marked to be
    // painted again: once, at the next WM_PAINT (no painting here, nothing called back into this
    // module), and only after such a change.
    if repaint {
        // SAFETY: our own tab control; no rectangle or region (the whole of it).
        let asked = unsafe {
            RedrawWindow(
                tab,
                std::ptr::null(),
                std::ptr::null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            )
        } != 0;
        if asked {
            PAGE_REPAINTS.fetch_add(1, Ordering::SeqCst);
        }
    }
    let mut inside = RECT::default();
    // SAFETY: our own list view.
    unsafe { GetClientRect(list, &mut inside) };
    let (name, state) = layout::name_column(inside.right, dpi, layout::scale(17, dpi));
    // SAFETY: messages to our own list view.
    unsafe {
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, name as LPARAM);
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 1, state as LPARAM);
    }
}

/// What `relayout` reads of the window's state once, before it measures (outside the borrow:
/// measuring sends messages to the controls).
struct LayoutState {
    font: HFONT,
    admin_note: String,
    regenerate: bool,
    confirming: bool,
    was_confirming: bool,
    has_selection: bool,
    page: usize,
    scroll: i32,
    /// The content width each page was laid out for last.
    widths: Vec<i32>,
    /// Each page's rows.
    pages: Vec<Vec<RowHandles>>,
}

/// One row's controls for measuring: its label (a note's edit), its values, and the field its
/// first value edits.
type RowHandles = (HWND, [HWND; 2], Option<Field>);

/// A page measured at one width (UAT-11-B1): its rows' kinds (each note with the lines it takes),
/// what was measured for each row, the height its content needs, and whether its confirmation's
/// note was really measured (R2-01).
struct MeasuredPage {
    width: i32,
    kinds: Vec<RowKind>,
    fits: Vec<layout::Fit>,
    content: i32,
    note_measured: bool,
}

/// Measures page `page_at` for a content width of `width`: each label and header title as its
/// static wraps it, each note and single row's value with the edit itself (sized to its width
/// first). `confirm_note` is the row of the page's confirmation note, measured fail closed.
fn measure_page(
    dialog: HWND,
    state: &LayoutState,
    page_at: usize,
    width: i32,
    dpi: u32,
    line_px: i32,
    confirm_note: Option<usize>,
) -> MeasuredPage {
    let columns = layout::columns(Rect::new(0, 0, width, 0), dpi);
    let mut note_measured = false;
    let mut kinds = Vec::new();
    let mut fits = Vec::new();
    let tab_kind = TABS.get(page_at).map(|(kind, _)| *kind);
    let model_rows = tab_kind.map_or(&[][..], model::rows);
    let handles = state.pages.get(page_at).map_or(&[][..], Vec::as_slice);
    for (at, (row, (label, values, edit))) in model_rows.iter().zip(handles).enumerate() {
        let text_lines = |hwnd: HWND, width: i32| {
            if hwnd.is_null() {
                return 1;
            }
            measured_lines(dialog, state.font, &window_text(hwnd), width, line_px, 1).unwrap_or(1)
        };
        let mut fit = layout::Fit::default();
        let kind = match row.kind {
            RowKind::Note(least) => {
                if confirm_note == Some(at) {
                    // UAT11-04: counted only by the note in the dialog's font now (a note in
                    // another font, or none, would count other lines): else unmeasured.
                    // SAFETY: a question to our own edit.
                    let in_font = !label.is_null()
                        && unsafe {
                            SendMessageW(
                                *label,
                                windows_sys::Win32::UI::WindowsAndMessaging::WM_GETFONT,
                                0,
                                0,
                            )
                        } as HFONT
                            == state.font;
                    let measured = if fault::take(Fault::ConfirmNoteUnmeasured) || !in_font {
                        None // as when no line can be counted, or there is no width
                    } else {
                        edit_lines(*label, columns.inner_w)
                    };
                    note_measured = measured.is_some();
                    RowKind::Note(measured.unwrap_or(least).max(least))
                } else {
                    RowKind::Note(
                        edit_lines(*label, columns.inner_w)
                            .unwrap_or(least)
                            .max(least),
                    )
                }
            }
            RowKind::Header => {
                fit.label = text_lines(values[0], columns.half_w)
                    .max(text_lines(values[1], columns.half_w));
                RowKind::Header
            }
            RowKind::Single if *edit == Some(Field::ServerAutostart) => RowKind::Single,
            RowKind::Single => {
                fit.label = text_lines(*label, columns.label_w);
                fit.value = edit_lines(values[0], columns.value_w).unwrap_or(1);
                RowKind::Single
            }
            kind @ (RowKind::Dual | RowKind::DualButton | RowKind::TallDual(_)) => {
                fit.label = text_lines(*label, columns.label_w);
                kind
            }
            kind @ RowKind::Actions => kind,
        };
        kinds.push(kind);
        fits.push(fit);
    }
    let rects = layout::page_fitted(Rect::new(0, 0, width, 0), dpi, line_px, &kinds, &fits);
    MeasuredPage {
        width,
        content: layout::content_height(&rects, 0, dpi),
        kinds,
        fits,
        note_measured,
    }
}

/// A control's text now.
fn window_text(hwnd: HWND) -> String {
    // SAFETY: questions about one of our own controls, into a buffer of the length it gives.
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..copied.max(0) as usize])
    }
}

/// The lines a multiline edit wraps its text into at a width of `width` (UAT-11-B1): the edit is
/// given that width (its height and place stay) and counts them itself, so a word longer than
/// the line (a path) is counted as the edit breaks it. `None` when there is no width, or it
/// counts none.
fn edit_lines(hwnd: HWND, width: i32) -> Option<u8> {
    const EM_GETLINECOUNT: u32 = 0xBA;
    if hwnd.is_null() || width <= 0 {
        return None;
    }
    let mut rect = RECT::default();
    // SAFETY: our own control: its size, then a question to it.
    let lines = unsafe {
        // UAT11-04: counted only at the width asked for: the edit's size not known, not given,
        // or another than asked is no count (fail closed), never one at the width it had.
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }
        if SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            width,
            (rect.bottom - rect.top).max(1),
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        ) == 0
        {
            return None;
        }
        let mut now = RECT::default();
        if GetWindowRect(hwnd, &mut now) == 0 || now.right - now.left != width {
            return None;
        }
        SendMessageW(hwnd, EM_GETLINECOUNT, 0, 0)
    };
    (lines > 0).then(|| u8::try_from(lines).unwrap_or(u8::MAX))
}

/// Whether a multiline edit shows every line of its text where it is now (R2-01, UAT-11-B1): its
/// first line is the first one shown, and the last character's line ends inside its formatting
/// rectangle. Asked of the edit itself, with its own font.
pub(crate) fn shows_whole(hwnd: HWND) -> bool {
    const EM_GETFIRSTVISIBLELINE: u32 = 0xCE;
    const EM_GETRECT: u32 = 0xB2;
    const EM_POSFROMCHAR: u32 = 0xD6;
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_GETFONT;
    if hwnd.is_null() {
        return false;
    }
    let length = window_text(hwnd).encode_utf16().count();
    // SAFETY: questions to one of our own edits; its DC is released at once, the font selected
    // into it put back; the rectangle is ours.
    unsafe {
        if SendMessageW(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0) != 0 {
            return false;
        }
        let mut format = RECT::default();
        SendMessageW(hwnd, EM_GETRECT, 0, &mut format as *mut RECT as LPARAM);
        // UAT11-04: no formatting rectangle, no font of its own (the system's would be measured),
        // no DC, a font that cannot be selected, no metrics, no place for the last character:
        // not shown whole (fail closed).
        if format.bottom <= format.top || format.right <= format.left {
            return false;
        }
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0);
        if font == 0 {
            return false;
        }
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return false;
        }
        let before = SelectObject(dc, font as _);
        let measured = if before.is_null() || before as isize == -1 {
            false // HGDI_ERROR or none: nothing selected, nothing to put back
        } else {
            let mut metrics: TEXTMETRICW = std::mem::zeroed();
            let measured = GetTextMetricsW(dc, &mut metrics) != 0;
            SelectObject(dc, before);
            let height = metrics.tmHeight;
            measured && height > 0 && {
                let last = if length == 0 {
                    Some((format.left, format.top))
                } else {
                    // The last character's top left corner, in the client area (x the low word,
                    // y the high word); -1 when the edit has no place for it.
                    let at = SendMessageW(hwnd, EM_POSFROMCHAR, length - 1, 0);
                    (at != -1).then(|| {
                        (
                            i32::from((at & 0xFFFF) as u16 as i16),
                            i32::from(((at >> 16) & 0xFFFF) as u16 as i16),
                        )
                    })
                };
                last.is_some_and(|(left, top)| {
                    left >= format.left
                        && left < format.right
                        && top >= format.top
                        && top + height <= format.bottom
                })
            }
        };
        ReleaseDC(hwnd, dc);
        measured
    }
}

/// The width of a vertical scroll bar at `dpi`.
fn scroll_bar_width(dpi: u32) -> i32 {
    api::system_metric_for_dpi(SM_CXVSCROLL, dpi).unwrap_or_else(|| {
        // SAFETY: a question about the system's metrics.
        let system = unsafe { GetSystemMetrics(SM_CXVSCROLL) };
        let system_dpi = window_dpi(std::ptr::null_mut());
        (i64::from(system) * i64::from(dpi) / i64::from(system_dpi.max(1))) as i32
    })
}

/// The page area's scroll bar for a page of `content` pixels in an area `view` high, at
/// `position`: Windows shows it only when the page is taller than the area.
fn set_scroll_bar(host: HWND, content: i32, view: i32, position: i32) {
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: (content - 1).max(0),
        nPage: u32::try_from(view.max(0)).unwrap_or(0),
        nPos: position,
        nTrackPos: 0,
    };
    // SAFETY: our own page area; the struct lives for the call.
    unsafe { SetScrollInfo(host, SB_VERT as _, &info, 1) };
}

/// Scrolls the page shown to `position` (clamped to it): its controls are moved by the scroll (no
/// layout or measuring again), the scroll bar follows, and the page area is painted again.
fn scroll_to(position: i32) {
    let Some((host, moves)) = with_gui(|gui| {
        let position = layout::clamp_scroll(position, gui.content_h, gui.view_h);
        if position == gui.scroll {
            return None;
        }
        gui.scroll = position;
        publish_scroll(position, gui.view_h, gui.content_h);
        let moves: Vec<(HWND, Rect)> = gui
            .shown_rects
            .iter()
            .map(|(hwnd, rect)| (*hwnd, Rect::new(rect.x, rect.y - position, rect.w, rect.h)))
            .collect();
        for (hwnd, rect) in &moves {
            gui.placed.insert(*hwnd as usize, *rect);
        }
        set_scroll_bar(gui.pages_host, gui.content_h, gui.view_h, position);
        Some((gui.pages_host, moves))
    })
    .flatten() else {
        return;
    };
    for (hwnd, rect) in moves {
        // SAFETY: one of our own controls; painted with the page area below.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
            )
        };
    }
    // SAFETY: our own page area and its controls, painted again now.
    unsafe {
        RedrawWindow(
            host,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        )
    };
    SCROLLS.fetch_add(1, Ordering::SeqCst);
}

/// A scroll-bar request (or the wheel's lines) for the page shown.
fn scroll_page(request: layout::ScrollRequest) {
    if let Some(position) = with_gui(|gui| {
        layout::scroll_request(gui.scroll, request, gui.line_px, gui.view_h, gui.content_h)
    }) {
        scroll_to(position);
    }
}

/// The wheel turned by `delta` over the page area (or a control in it that passes it on).
fn scroll_wheel(delta: i32) {
    let mut per_notch: u32 = 3;
    // SAFETY: the user's setting, into a u32 of ours.
    unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            &mut per_notch as *mut u32 as *mut c_void,
            0,
        )
    };
    let lines = with_gui(|gui| {
        let page_lines = gui.view_h / gui.line_px.max(1);
        let (lines, carry) = layout::wheel_lines(delta, gui.wheel_carry, per_notch, page_lines);
        gui.wheel_carry = carry;
        lines
    })
    .unwrap_or(0);
    if lines != 0 {
        scroll_page(layout::ScrollRequest::Wheel(lines));
    }
}

/// UAT-11-B2: after a key in the dialog (Tab, Shift+Tab, a mnemonic), the control that has the
/// focus now is scrolled into view if it is in the page area and not shown whole; a control of a
/// confirmation (its action row, its note) shows the whole confirmation. Only a focus that moved
/// is revealed: a scroll of the person's own is not undone while the focus stays.
fn reveal_focus() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    // SAFETY: the focus of this thread.
    let focus = unsafe { GetFocus() };
    let Some((host, position, view, content, span)) = with_gui(|gui| {
        if focus.is_null() || gui.revealed == focus as usize {
            return None;
        }
        gui.revealed = focus as usize;
        Some((
            gui.pages_host,
            gui.scroll,
            gui.view_h,
            gui.content_h,
            gui.confirm_span,
        ))
    })
    .flatten() else {
        return;
    };
    // SAFETY: questions about our own windows; the points are ours.
    let (top, bottom) = unsafe {
        if IsChild(host, focus) == 0 {
            return;
        }
        let mut rect = RECT::default();
        GetWindowRect(focus, &mut rect);
        let mut corners = [
            POINT {
                x: rect.left,
                y: rect.top,
            },
            POINT {
                x: rect.right,
                y: rect.bottom,
            },
        ];
        MapWindowPoints(std::ptr::null_mut(), host, corners.as_mut_ptr(), 2);
        (corners[0].y + position, corners[1].y + position)
    };
    let (top, bottom) = match span {
        Some((first, last)) if top < last && bottom > first => (first, last),
        _ => (top, bottom),
    };
    scroll_to(layout::reveal(position, view, top, bottom, content));
}

/// The window's DPI changed (or, while it is placed, turned out to be another): the font for the
/// new DPI goes to every control, then the old one is deleted; the window takes the rectangle
/// Windows suggests (or the initial size at the new DPI, centred where it is); the controls are laid
/// out again. Its generation, selection and page stay as they are.
fn change_dpi(dialog: HWND, raw: u32, suggested: Option<RECT>) {
    let dpi = layout::sane_dpi(raw);
    let font = make_font(dpi);
    let line_px = line_height(dialog, &font, dpi);
    let handle = font.handle;
    let mut font = Some(font);
    let swapped = with_gui(|gui| {
        gui.dpi = dpi;
        gui.line_px = line_px;
        let new = font.take().expect("the new font");
        (std::mem::replace(&mut gui.font, new), gui.controls())
    });
    let Some((old, controls)) = swapped else {
        // No state (or it is borrowed): the new font is used by nothing.
        if let Some(font) = font {
            free_font(font);
        }
        return;
    };
    LAID_OUT_DPI.store(dpi, Ordering::SeqCst);
    for control in controls {
        // SAFETY: our own control; the new font is the state's now.
        unsafe { SendMessageW(control, WM_SETFONT, handle as WPARAM, 0) };
    }
    // No control uses the old font any more.
    free_font(old);
    match suggested {
        Some(rect) => {
            // SAFETY: our own window.
            unsafe {
                SetWindowPos(
                    dialog,
                    std::ptr::null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
        // SAFETY: our own window, on the monitor it is on.
        None => unsafe {
            place(
                dialog,
                dpi,
                MonitorFromWindow(dialog, MONITOR_DEFAULTTONEAREST),
            )
        },
    }
    relayout(dialog);
    // UAT-11-B3: every control's font changed without a repaint (WM_SETFONT above), and a control
    // made smaller keeps what it showed (Windows copies its old pixels when it is moved): the
    // dialog clips its children, so invalidating the dialog alone left them, the list's caption in
    // the old size most of all, on the screen. The whole window, every control and its frame, is
    // marked to be painted again: at the next WM_PAINT (nothing painted here).
    // SAFETY: our own window; no rectangle or region (the whole of it).
    let asked = unsafe {
        RedrawWindow(
            dialog,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME,
        )
    } != 0;
    if asked {
        DPI_REPAINTS.fetch_add(1, Ordering::SeqCst);
    }
}

/// Sizes the window to its initial client area at `dpi`, centred in the work area of `monitor`
/// (never larger than that area).
///
/// # Safety
/// `dialog` is our own window and `monitor` a monitor handle (or null: the primary one).
unsafe fn place(dialog: HWND, dpi: u32, monitor: *mut c_void) {
    let size = window_size(dpi, layout::initial_client(dpi));
    // SAFETY: a zeroed MONITORINFO with its size, filled by Windows.
    let area = unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let monitor = if monitor.is_null() {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        } else {
            monitor
        };
        (GetMonitorInfoW(monitor, &mut info) != 0).then(|| {
            let area = info.rcWork;
            Rect::new(
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
            )
        })
    };
    let at = match area {
        Some(area) => layout::centered(size, area),
        None => Rect::new(0, 0, size.0, size.1),
    };
    // SAFETY: our own window.
    unsafe {
        SetWindowPos(
            dialog,
            std::ptr::null_mut(),
            at.x,
            at.y,
            at.w,
            at.h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// Places the new window on the monitor of the pointer (where the tray's menu was), at that
/// monitor's DPI, then shows it with the focus on the list (or Close, with no instance).
fn show(dialog: HWND) {
    let Some(dpi) = with_gui(|gui| gui.dpi) else {
        return;
    };
    // SAFETY: our own window; the pointer's position and its monitor are only read.
    unsafe {
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        place(
            dialog,
            dpi,
            MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY),
        );
    }
    // Moved to a monitor of another DPI (and maybe not told: the window is still hidden).
    let now = window_dpi(dialog);
    if now != dpi {
        change_dpi(dialog, now, None);
    }
    relayout(dialog);
    let first = with_gui(|gui| {
        if gui.rows.is_empty() {
            gui.close
        } else {
            gui.list
        }
    });
    // SAFETY: our own window and control; it may not get the foreground (Windows decides).
    unsafe {
        ShowWindow(dialog, SW_SHOWNORMAL);
        SetForegroundWindow(dialog);
        if let Some(first) = first {
            FIRST_FOCUS.store(first as usize, Ordering::SeqCst);
            SendMessageW(dialog, WM_NEXTDLGCTL, first as WPARAM, 1);
            // The dialog may not have been made the foreground window (Windows decides): the focus
            // is put on the control directly as well, so it is there however it was shown.
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(first);
        }
    }
}

// The template (classic `DLGTEMPLATE`): no items, no font of its own (the controls are made in
// `WM_INITDIALOG` and given the message font for the window's DPI).
fn push_text(words: &mut Vec<u16>, text: &str) {
    words.extend(text.encode_utf16());
    words.push(0);
}

fn push_u32(words: &mut Vec<u16>, value: u32) {
    words.push(value as u16);
    words.push((value >> 16) as u16);
}

/// The dialog's template as 16-bit words: its styles, no items, no menu, the dialog class, the
/// title. Its size is set once its DPI is known (`show`).
pub fn template(title: &str) -> Vec<u16> {
    let mut words = Vec::new();
    push_u32(&mut words, DIALOG_STYLE);
    push_u32(&mut words, DIALOG_EX_STYLE);
    words.push(0); // no items
    for value in [0i16, 0, 100, 60] {
        words.push(value as u16);
    }
    words.push(0); // no menu
    words.push(0); // the standard dialog class
    push_text(&mut words, title);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicked_orphan_request_keeps_its_id_across_snapshot_update_and_is_one_shot() {
        let mut snapshot = model::snapshot(
            Vec::new(),
            crate::view::SettingsNote::InForce,
            model::ControllerHealth::Live,
            true,
        );
        snapshot.orphan_ids = vec![
            "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            "7c9e6679-7425-40de-944b-e07fc1f90ae7".into(),
        ];
        let first = snapshot.orphan_ids[0].clone();
        let ask = OrphanRecoveryAsk {
            generation: 8,
            instance_id: first.clone(),
        };
        assert_eq!(
            displayed_orphan_target_for_generation(8, 8, &snapshot),
            Some(first.as_str())
        );
        assert_eq!(
            displayed_orphan_target_for_generation(7, 8, &snapshot),
            None,
            "an old dialog generation cannot issue a recovery"
        );

        clear_orphan_recovery(8);
        assert!(store_orphan_recovery(ask.clone()));
        assert!(
            !store_orphan_recovery(OrphanRecoveryAsk {
                generation: 8,
                instance_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".into(),
            }),
            "a second click cannot overwrite the pending target"
        );

        snapshot.orphan_ids.remove(0);
        assert_eq!(
            displayed_orphan_target_for_generation(8, 8, &snapshot),
            Some("7c9e6679-7425-40de-944b-e07fc1f90ae7"),
            "the newly displayed target is B"
        );
        assert_eq!(
            take_orphan_recovery(7),
            None,
            "old generation event is rejected"
        );
        assert_eq!(
            take_orphan_recovery(8),
            Some(ask),
            "queued click still names A"
        );
        assert_eq!(
            take_orphan_recovery(8),
            None,
            "duplicate event cannot reuse the ask"
        );
        assert!(
            !model::orphan_recovery_target_matches(
                &snapshot,
                "0f8fad5b-d9cb-469f-a165-70867728950e"
            ),
            "A's delayed request cannot be read as B"
        );
        assert!(
            model::orphan_recovery_target_matches(
                &snapshot,
                "7c9e6679-7425-40de-944b-e07fc1f90ae7"
            ),
            "a new explicit B request can match the updated display"
        );
        snapshot.orphan_ids.clear();
        assert_eq!(
            displayed_orphan_target_for_generation(8, 8, &snapshot),
            None
        );
        assert!(
            !model::orphan_recovery_target_matches(
                &snapshot,
                "7c9e6679-7425-40de-944b-e07fc1f90ae7"
            ),
            "a disappeared target is rejected"
        );

        clear_orphan_recovery(8);
        assert!(store_orphan_recovery(OrphanRecoveryAsk {
            generation: 9,
            instance_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".into(),
        }));
        assert_eq!(
            take_orphan_recovery(8),
            None,
            "old dialog generation cannot consume it"
        );
        assert_eq!(take_orphan_recovery(9).unwrap().generation, 9);
        clear_orphan_recovery(9);
    }

    #[test]
    fn hidden_orphan_notice_does_not_capture_recovery_even_if_id_remains_in_snapshot() {
        let mut snapshot = model::snapshot(
            Vec::new(),
            crate::view::SettingsNote::InForce,
            model::ControllerHealth::Live,
            true,
        );
        snapshot.orphan_ids = vec!["0f8fad5b-d9cb-469f-a165-70867728950e".into()];
        assert!(orphan_notice_has_priority(&snapshot, Lang::En, true));
        assert!(!orphan_notice_has_priority(&snapshot, Lang::En, false));
        assert_eq!(
            orphan_recovery_target_if_notice_visible(&snapshot, Lang::En, true),
            Some("0f8fad5b-d9cb-469f-a165-70867728950e")
        );
        assert_eq!(
            orphan_recovery_target_if_notice_visible(&snapshot, Lang::En, false),
            None,
            "a direct WM_COMMAND cannot capture an ID hidden by another notice"
        );
        assert_eq!(
            model::displayed_orphan_target(&snapshot),
            Some("0f8fad5b-d9cb-469f-a165-70867728950e"),
            "an ID in the model is not actionable while a different notice is visible"
        );
        snapshot.orphan_recovery_busy = true;
        assert!(!orphan_notice_has_priority(&snapshot, Lang::En, true));
    }

    /// Review round 2 (R2-04): an event of another generation never takes, nor drops, the request
    /// waiting for its own generation; that generation's event takes it once.
    #[test]
    fn an_admin_request_is_taken_only_by_its_own_generation_and_only_once() {
        let ask = |generation| AdminAsk {
            generation,
            action: AdminAction::Withdraw,
            instance_id: "A".into(),
            saved_target: "A.sqlite3".into(),
            revision: 3,
            selection_epoch: 4,
        };
        ADMIN_ASK.with(|slot| *slot.borrow_mut() = Some(ask(2)));
        assert_eq!(take_admin(1), None, "a late event of generation 1");
        assert_eq!(admin_waiting(), Some(2), "generation 2's request stays");
        clear_admin_ask(1);
        assert_eq!(
            admin_waiting(),
            Some(2),
            "nor does generation 1's clearing drop it"
        );
        assert_eq!(take_admin(2), Some(ask(2)));
        assert_eq!(take_admin(2), None, "a duplicate event finds nothing");
        assert_eq!(admin_waiting(), None);
    }

    #[test]
    fn grant_requires_a_saved_instance_and_the_saved_target_but_keeps_other_draft_changes() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let new_id = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let target = r"C:\Vaults\saved.sqlite3";
        let saved = crate::settings::Instance {
            id: id.into(),
            name: "Saved".into(),
            description: None,
            vault_path: target.into(),
            listen_port: 8765,
            allow_hosts: Vec::new(),
            server_autostart: false,
        };
        let mut draft = Draft::new(crate::settings::Disk::Present(crate::settings::Settings {
            instances: vec![saved],
            ..crate::settings::Settings::default()
        }));
        assert!(saved_grant_target(Some(&draft), id, target));
        assert!(draft.set_text(id, Field::Name, "Unsaved name"));
        assert!(saved_grant_target(Some(&draft), id, target));
        assert_eq!(draft.get(id).unwrap().name, "Unsaved name");
        assert!(draft.set_text(id, Field::TargetVault, r"C:\Vaults\draft.sqlite3"));
        assert!(!saved_grant_target(Some(&draft), id, target));
        assert!(draft.add(new_id.into(), "New").is_ok());
        assert!(draft.set_text(new_id, Field::TargetVault, target));
        assert!(!saved_grant_target(Some(&draft), new_id, target));
        assert!(!saved_grant_target(None, id, target));
    }

    #[test]
    fn a_confirmation_cannot_be_redirected_to_another_saved_subject() {
        let ask = AdminAsk {
            generation: 2,
            action: AdminAction::Approve,
            instance_id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            saved_target: r"C:\Vaults\one.sqlite3".into(),
            revision: 7,
            selection_epoch: 4,
        };
        assert!(confirmation_matches(
            &ask,
            &ask.instance_id,
            &ask.saved_target,
            7,
            4
        ));
        assert!(!confirmation_matches(
            &ask,
            "7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &ask.saved_target,
            7,
            4
        ));
        assert!(!confirmation_matches(
            &ask,
            &ask.instance_id,
            r"C:\Vaults\two.sqlite3",
            7,
            4
        ));
        assert!(!confirmation_matches(
            &ask,
            &ask.instance_id,
            &ask.saved_target,
            8,
            4
        ));
        assert!(!confirmation_matches(
            &ask,
            &ask.instance_id,
            &ask.saved_target,
            7,
            5
        ));
    }

    #[test]
    fn grant_confirmation_always_explains_replacement_credentials_and_generation_effects() {
        use crate::admin::{Relation, StatusReport, TargetState};
        let states = [
            None,
            Some(model::ApprovalView::Unchecked),
            Some(model::ApprovalView::Checking),
            Some(model::ApprovalView::Failed("status_failed".into())),
            Some(model::ApprovalView::Unknown),
            Some(model::ApprovalView::Known(StatusReport {
                approval: Relation::None,
                generation: None,
                mode: None,
                target: TargetState::Unavailable,
            })),
            Some(model::ApprovalView::Known(StatusReport {
                approval: Relation::ThisTarget,
                generation: Some("old".into()),
                mode: None,
                target: TargetState::Present,
            })),
            Some(model::ApprovalView::Known(StatusReport {
                approval: Relation::OtherTarget,
                generation: Some("old".into()),
                mode: None,
                target: TargetState::Present,
            })),
            Some(model::ApprovalView::Known(StatusReport {
                approval: Relation::TargetUnverified,
                generation: None,
                mode: None,
                target: TargetState::Unavailable,
            })),
        ];
        for lang in [Lang::Ja, Lang::En] {
            for state in &states {
                let message =
                    grant_confirmation_text(lang, "Alpha", r"C:\Vaults\a.sqlite3", state.as_ref());
                assert!(match lang {
                    Lang::Ja => message.contains("Alpha の保存済みVault"),
                    Lang::En => message.contains("Alpha's saved vault"),
                });
                match lang {
                    Lang::Ja => {
                        for phrase in [
                            "別Targetの承認",
                            "旧HTTP資格情報",
                            "新しい承認世代",
                            "従来世代",
                            "即時",
                            "Cancel",
                        ] {
                            assert!(message.contains(phrase), "{message}");
                        }
                    }
                    Lang::En => {
                        for phrase in [
                            "approval for another target",
                            "old HTTP credentials",
                            "new approval generation",
                            "old generation",
                            "immediate",
                            "Cancel",
                        ] {
                            assert!(message.contains(phrase), "{message}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn what_a_generations_window_is_comes_from_the_record_never_from_another_generation() {
        // Alive wins: the window exists, whatever was recorded.
        assert_eq!(classify(3, true, 0, ATTEMPT_NONE), DialogSeen::Alive);
        // Another generation's attempt says nothing about this one: not run.
        for attempt in [
            ATTEMPT_RUNNING,
            ATTEMPT_MADE,
            ATTEMPT_FAILED,
            ATTEMPT_DESTROYED,
        ] {
            assert_eq!(classify(3, false, 2, attempt), DialogSeen::NotRun);
            assert_eq!(classify(3, false, 4, attempt), DialogSeen::NotRun);
        }
        assert_eq!(classify(3, false, 3, ATTEMPT_RUNNING), DialogSeen::Running);
        assert_eq!(classify(3, false, 3, ATTEMPT_FAILED), DialogSeen::Failed);
        assert_eq!(classify(3, false, 3, ATTEMPT_MADE), DialogSeen::Gone);
        assert_eq!(classify(3, false, 3, ATTEMPT_DESTROYED), DialogSeen::Gone);
        assert_eq!(classify(3, false, 3, ATTEMPT_NONE), DialogSeen::NotRun);
    }

    #[test]
    fn no_window_of_another_generation_is_destroyed_raised_counted_alive_or_updated() {
        // No dialog window exists in the unit tests: no generation is alive, and nothing is
        // destroyed, raised or updated for any.
        for generation in [0, 1, 2, u64::MAX] {
            assert!(!is_alive(generation));
            assert!(!destroy(generation));
            assert!(!front(generation));
            sync(generation);
        }
        assert_eq!(current_generation(), None);
        assert!(!destroy_current());
        sync_current();
        assert_eq!(updates(), 0);
        assert!(control(ids::LIST).is_null());
    }

    #[test]
    fn an_offer_is_for_one_generation_is_new_only_when_it_differs_and_can_be_withdrawn() {
        use crate::dialog_model::{snapshot, ControllerHealth};
        use crate::view::SettingsNote;
        let empty = || {
            snapshot(
                Vec::new(),
                SettingsNote::InForce,
                ControllerHealth::Live,
                true,
            )
        };
        let first = offer(5, empty()).expect("a first offer");
        assert_eq!(
            offer(5, empty()),
            None,
            "the same snapshot again: nothing new"
        );
        let other = offer(6, empty()).expect("another generation's is new");
        assert!(other > first);
        let mut changed = empty();
        changed.controller = ControllerHealth::Ended;
        assert!(offer(6, changed).unwrap() > other);
        // Only the window of the offer's generation gets it: never an earlier or a later one.
        OFFER.with(|held| {
            let held = held.borrow();
            assert!(for_generation(held.as_ref(), 6).is_some());
            for other in [0, 5, 7, u64::MAX] {
                assert!(for_generation(held.as_ref(), other).is_none(), "{other}");
            }
        });
        withdraw();
        assert!(OFFER.with(|offer| offer.borrow().is_none()));
        assert!(OFFER.with(|held| for_generation(held.borrow().as_ref(), 6).is_none()));
        assert!(
            offer(6, empty()).is_some(),
            "after a withdrawal, offered anew"
        );
        withdraw();
    }

    #[test]
    fn only_a_click_of_close_closes_the_dialog_and_enter_never_does() {
        let with = |id: usize, code: usize| id | (code << 16);
        assert!(is_close_command(with(IDCANCEL, BN_CLICKED)));
        // Enter (IDOK: there is no such button): never closes, and never applies anything.
        assert!(!is_close_command(with(IDOK, BN_CLICKED)));
        // Other notifications of Close: an accelerator's 1, BN_DBLCLK 5, BN_SETFOCUS 6,
        // BN_KILLFOCUS 7.
        for code in [1, 5, 6, 7, 0xFFFF] {
            assert!(!is_close_command(with(IDCANCEL, code)), "{code}");
        }
        // Other controls, clicked or changed (an edit's EN_CHANGE is 0x300).
        for id in [0, 3, ids::STATUS as usize, ids::LIST as usize, 0xFFFF] {
            assert!(!is_close_command(with(id, BN_CLICKED)), "{id}");
            assert!(!is_close_command(with(id, 0x300)), "{id}");
        }
    }

    #[test]
    fn ctrl_tab_goes_round_the_pages_both_ways() {
        assert_eq!(next_page(0, 3, true), 1);
        assert_eq!(next_page(2, 3, true), 0);
        assert_eq!(next_page(0, 3, false), 2);
        assert_eq!(next_page(1, 3, false), 0);
        assert_eq!(next_page(0, 0, true), 0, "never a division by zero");
    }

    #[test]
    fn every_control_id_is_used_once() {
        let all = ids::all();
        for (at, id) in all.iter().enumerate() {
            assert!(!all[at + 1..].contains(id), "{id} twice");
        }
        // Close is the id Esc sends; no control has the id Enter sends.
        assert_eq!(ids::CLOSE, IDCANCEL as i32);
        assert!(!all.contains(&(IDOK as i32)));
        assert_eq!(all.iter().filter(|id| **id == IDCANCEL as i32).count(), 1);
        // Slice 2C-4: OK is never the id Enter sends; the Browse button is the target row's.
        assert_ne!(ids::OK, IDOK as i32);
        assert!(all.contains(&ids::OK) && all.contains(&ids::APPLY) && all.contains(&ids::ADD));
        let browse = (1000..2000).filter(|id| is_browse(*id)).collect::<Vec<_>>();
        assert_eq!(browse.len(), 1);
        assert!(all.contains(&browse[0]));
    }

    /// Slice 2C-4: a save asked for by one generation's dialog is never handed on for another's,
    /// and is taken once.
    #[test]
    fn a_save_asked_for_is_taken_once_and_only_for_its_own_generation() {
        let ask = |generation| SaveAsk {
            generation,
            id: 1,
            close_after: false,
            basis: Disk::Missing,
            next: Settings::default(),
        };
        SAVE_ASK.with(|slot| *slot.borrow_mut() = Some(ask(3)));
        assert_eq!(save_waiting(), Some(3));
        assert_eq!(take_save(4), None, "another generation's");
        assert_eq!(
            save_waiting(),
            None,
            "and it is dropped, never handed on later"
        );
        SAVE_ASK.with(|slot| *slot.borrow_mut() = Some(ask(3)));
        assert_eq!(take_save(3), Some(ask(3)));
        assert_eq!(take_save(3), None, "once");
        // Nothing is waited for and nothing is open without a dialog.
        assert!(!saving_now() && !picker_open());
        assert!(!close_picker());
        assert!(!destroy_owner_after_picker(std::ptr::null_mut()));
    }

    #[test]
    fn the_template_is_a_resizable_dialog_with_its_title_and_no_items() {
        for lang in [Lang::Ja, Lang::En] {
            let title = t(lang, Key::DialogTitle);
            let words = template(&title);
            let style = u32::from(words[0]) | (u32::from(words[1]) << 16);
            assert_eq!(style, DIALOG_STYLE);
            assert_ne!(style & WS_THICKFRAME, 0, "resizable");
            assert_eq!(style & WS_VISIBLE, 0, "shown once placed");
            assert_eq!(
                style & 0x40,
                0,
                "no DS_SETFONT: the font is the window's DPI's"
            );
            let ex = u32::from(words[2]) | (u32::from(words[3]) << 16);
            assert_eq!(ex, DIALOG_EX_STYLE);
            assert_eq!(words[4], 0, "no items");
            assert_eq!((words[9], words[10]), (0, 0), "no menu, the dialog class");
            let end = 11 + words[11..].iter().position(|w| *w == 0).unwrap();
            assert_eq!(String::from_utf16(&words[11..end]).unwrap(), title);
            assert_eq!(end + 1, words.len(), "nothing after the title");
        }
    }
}
