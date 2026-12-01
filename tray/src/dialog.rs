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
use crate::dialog_model::{self as model, DialogSnapshot, InstanceSnapshot, ListRow, TABS};
use crate::fault::{self, Fault};
use crate::i18n::{fill, t, Key, Lang};
use crate::uiflow::DialogSeen;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, DrawTextW, GetDC, GetDeviceCaps, GetMonitorInfoW,
    GetStockObject, GetTextMetricsW, InvalidateRect, MonitorFromPoint, MonitorFromWindow,
    ReleaseDC, SelectObject, DEFAULT_GUI_FONT, DT_CALCRECT, DT_EXPANDTABS, DT_NOPREFIX,
    DT_WORDBREAK, HFONT, LOGPIXELSY, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    LVCOLUMNW, LVITEMW, LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE,
    LVM_SETITEMTEXTW, LVN_ITEMCHANGED, NMHDR, NMLISTVIEW, TCITEMW, TCM_ADJUSTRECT, TCM_GETCURSEL,
    TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE, WC_LISTVIEWW, WC_TABCONTROLW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateDialogIndirectParamW, CreateWindowExW, DestroyWindow, GetClientRect,
    GetCursorPos, GetDlgItem, GetNextDlgTabItem, GetWindowLongPtrW, IsChild, LoadIconW, MoveWindow,
    PostMessageW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, DLGTEMPLATE, GWLP_USERDATA, MINMAXINFO, MSG,
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
    SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO,
    WM_INITDIALOG, WM_KEYDOWN, WM_NCDESTROY, WM_NEXTDLGCTL, WM_NOTIFY, WM_SETFONT, WM_SETICON,
    WM_SIZE,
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

/// What Enter sends a dialog with no default button: never acted on (no Save or Apply by Enter).
pub const IDOK: usize = 1;
/// Close and Esc.
pub const IDCANCEL: usize = 2;

/// The dialog's control ids, all of them here; none is used twice (`all`, tested).
pub mod ids {
    /// The Close button (Esc arrives as it).
    pub const CLOSE: i32 = super::IDCANCEL as i32;
    pub const LIST_LABEL: i32 = 100;
    pub const LIST: i32 = 101;
    pub const TAB: i32 = 102;
    pub const STATUS: i32 = 103;
    /// The text on the page area when there is no instance, or none is selected.
    pub const EMPTY: i32 = 104;
    /// Page `page`'s row `row`: its label (a note's text) is part 0, its values (the header's two
    /// titles) parts 1 and 2, and the name of a two-value row's second value (for screen readers)
    /// part 3. The page's controls are children of the tab control.
    pub const fn page(page: usize, row: usize, part: usize) -> i32 {
        1000 + 100 * page as i32 + PARTS as i32 * row as i32 + part as i32
    }

    /// Ids per row.
    pub const PARTS: usize = 4;

    /// Every id the dialog uses.
    pub fn all() -> Vec<i32> {
        let mut all = vec![CLOSE, LIST_LABEL, LIST, TAB, STATUS, EMPTY];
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
    // SAFETY: looks up a child of our own dialog (or of its tab control) by id; changes nothing.
    unsafe {
        let direct = GetDlgItem(dialog, id);
        if !direct.is_null() {
            return direct;
        }
        GetDlgItem(GetDlgItem(dialog, ids::TAB), id)
    }
}

/// The UI's latest snapshot for the dialog of `generation`. Returns its number when it is new, or
/// `None` when it is the one offered already (then nothing needs to be told). Called by the UI
/// under its borrow: it only stores the snapshot.
pub fn offer(generation: u64, snapshot: DialogSnapshot) -> Option<u64> {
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
    OFFER.with(|offer| *offer.borrow_mut() = None);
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
pub fn destroy(generation: u64) -> bool {
    if !is_alive(generation) || fault::take(Fault::DestroyWindowFail) {
        return false;
    }
    // SAFETY: our own dialog, on the thread that made it; its procedure borrows nothing of the UI.
    unsafe { DestroyWindow(current()) != 0 }
}

/// Destroys whatever dialog exists (the quit's last step, before the owner goes).
pub fn destroy_current() -> bool {
    let dialog = current();
    // SAFETY: as in `destroy`.
    !dialog.is_null() && unsafe { DestroyWindow(dialog) != 0 }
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

fn post(dialog: HWND, event: isize) {
    // SAFETY: reads the generation stored at WM_INITDIALOG; 0 for a window that never got it.
    let generation = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as u64;
    let owner = OWNER.load(Ordering::SeqCst) as HWND;
    if event == EVENT_DESTROYED && fault::take(Fault::DestroyedEventLost) {
        return;
    }
    if generation != 0 && !owner.is_null() {
        // SAFETY: a posted message to the tray's own window; never waits.
        unsafe { PostMessageW(owner, WM_DIALOG_EVENT, generation as WPARAM, event) };
    }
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
            if is_close_command(wparam) {
                // Esc arrives here as IDCANCEL (`IsDialogMessageW`). Only a request: the UI closes.
                post(dialog, EVENT_CLOSE);
                1
            } else {
                0
            }
        }
        WM_CLOSE => {
            post(dialog, EVENT_CLOSE);
            1
        }
        WM_SIZE => {
            relayout(dialog);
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
}

struct Gui {
    dialog: HWND,
    lang: Lang,
    dpi: u32,
    line_px: i32,
    font: Font,
    list_label: HWND,
    list: HWND,
    tab: HWND,
    status: HWND,
    close: HWND,
    empty: HWND,
    /// The rows of each page, in the order of `TABS`.
    pages: Vec<Vec<PageRow>>,
    /// What each control shows now and whether it is visible: only a change is made (a value that
    /// stays the same keeps its selection and scroll position).
    texts: HashMap<usize, String>,
    visible: HashMap<usize, bool>,
    /// The number of the snapshot shown, and the snapshot.
    version: u64,
    snapshot: Option<Rc<DialogSnapshot>>,
    /// The list as shown, and the selected instance: by its id; its row only to find a neighbour.
    rows: Vec<ListRow>,
    selected: Option<String>,
    selected_row: Option<usize>,
    page: usize,
}

impl Gui {
    fn controls(&self) -> Vec<HWND> {
        let mut all = vec![
            self.list_label,
            self.list,
            self.tab,
            self.status,
            self.close,
            self.empty,
        ];
        for row in self.pages.iter().flatten() {
            all.extend(
                std::iter::once(row.label)
                    .chain(row.values)
                    .chain([row.second_name])
                    .filter(|hwnd| !hwnd.is_null()),
            );
        }
        all
    }

    fn selected_instance(&self) -> Option<&InstanceSnapshot> {
        let id = self.selected.as_deref()?;
        self.snapshot
            .as_ref()?
            .instances
            .iter()
            .find(|instance| instance.status.id == id)
    }

    /// The texts that changed: the status line, the empty page's text, the selected instance's
    /// values (none is touched without a selection: its page is hidden then).
    fn changed_texts(&mut self) -> Vec<(HWND, String)> {
        let Some(snapshot) = self.snapshot.clone() else {
            return Vec::new();
        };
        let mut wanted = vec![
            (self.status, model::status_line(&snapshot, self.lang)),
            (self.empty, model::empty_text(&snapshot, self.lang)),
        ];
        if let Some(instance) = self.selected_instance() {
            for (at, (tab, _)) in TABS.iter().enumerate() {
                let mut values = model::values(*tab, instance, self.lang).into_iter();
                for row in self.pages[at].iter().filter(|row| row.holds_values) {
                    for hwnd in row.values.iter().filter(|hwnd| !hwnd.is_null()) {
                        if let Some(text) = values.next() {
                            wanted.push((*hwnd, text));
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

    /// The controls whose visibility changes: the selected page's rows when an instance is
    /// selected, else the empty page's text.
    fn changed_visibility(&mut self) -> Vec<(HWND, bool)> {
        let has = self.selected_instance().is_some();
        let mut wanted = vec![(self.empty, !has)];
        for (at, rows) in self.pages.iter().enumerate() {
            for row in rows {
                for hwnd in std::iter::once(row.label)
                    .chain(row.values)
                    .chain([row.second_name])
                {
                    if !hwnd.is_null() {
                        wanted.push((hwnd, has && at == self.page));
                    }
                }
            }
        }
        wanted
            .into_iter()
            .filter(|(hwnd, show)| self.visible.insert(*hwnd as usize, *show) != Some(*show))
            .collect()
    }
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

/// Carries out a plan. The list's own notifications of these changes are ignored (`OURS`).
fn run(plan: Plan) {
    if let Some(list) = plan.list {
        let ours = Ours::hold();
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
        drop(ours);
    }
    for (hwnd, text) in plan.texts {
        let text = wide(&text);
        // SAFETY: one of our own controls; the text lives for the call.
        unsafe { SetWindowTextW(hwnd, text.as_ptr()) };
    }
    for (hwnd, show) in plan.shows {
        // SAFETY: one of our own controls.
        unsafe { ShowWindow(hwnd, if show { SW_SHOW } else { SW_HIDE }) };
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
fn apply_snapshot(snapshot: Rc<DialogSnapshot>, version: u64) {
    let plan = with_gui(|gui| {
        if version <= gui.version {
            return None;
        }
        gui.version = version;
        let rows = model::list_rows(&snapshot, gui.lang);
        let same_order =
            rows.len() == gui.rows.len() && rows.iter().zip(&gui.rows).all(|(a, b)| a.id == b.id);
        let mut plan = Plan {
            list: Some(gui.list),
            ..Plan::default()
        };
        if same_order {
            for (at, (new, old)) in rows.iter().zip(&gui.rows).enumerate() {
                if new.name != old.name {
                    plan.cells.push((at, 0, new.name.clone()));
                }
                if new.state != old.state {
                    plan.cells.push((at, 1, new.state.clone()));
                }
            }
        } else {
            let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
            let row = model::reselect(gui.selected.as_deref(), gui.selected_row, &ids);
            gui.selected = row.map(|at| ids[at].to_owned());
            gui.selected_row = row;
            plan.rebuild = Some(rows.clone());
            plan.select = Some(row);
        }
        gui.rows = rows;
        gui.snapshot = Some(Rc::clone(&snapshot));
        plan.texts = gui.changed_texts();
        plan.shows = gui.changed_visibility();
        Some(plan)
    })
    .flatten();
    if let Some(plan) = plan {
        run(plan);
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
        let row = usize::try_from(row)
            .ok()
            .filter(|row| *row < gui.rows.len());
        gui.selected_row = row;
        gui.selected = row.map(|at| gui.rows[at].id.clone());
        (
            Plan {
                texts: gui.changed_texts(),
                shows: gui.changed_visibility(),
                ..Plan::default()
            },
            row.is_none(),
            gui.tab,
        )
    });
    let Some((plan, none, tab)) = plan else {
        return;
    };
    run(plan);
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
    if dialog.is_null() || message.message != WM_KEYDOWN {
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
    let key = message.wParam as u16;
    let forward = match key {
        k if k == VK_TAB => !shift,
        k if k == VK_NEXT => true,
        k if k == VK_PRIOR => false,
        _ => return false,
    };
    if !ours || !control {
        return false;
    }
    turn_page(forward);
    true
}

/// Shows the next (or previous) page, as a click on its tab would.
pub fn turn_page(forward: bool) {
    let Some((tab, page)) = with_gui(|gui| (gui.tab, gui.page)) else {
        return;
    };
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

/// The user chose another page.
fn on_page_change() {
    let Some(tab) = with_gui(|gui| gui.tab) else {
        return;
    };
    // SAFETY: a query to our own tab control.
    let page = unsafe { SendMessageW(tab, TCM_GETCURSEL, 0, 0) };
    let plan = with_gui(|gui| {
        if let Ok(page) = usize::try_from(page) {
            if page < TABS.len() {
                gui.page = page;
            }
        }
        Plan {
            shows: gui.changed_visibility(),
            ..Plan::default()
        }
    });
    if let Some(plan) = plan {
        run(plan);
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
const BS_PUSHBUTTON: u32 = 0;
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

/// How many lines `text` takes when wrapped at `width` in `font` (as a static wraps it), at least
/// `least` (review round 1, S2C3-05: a note is laid out for its measured height, never cut). `least`
/// when it cannot be measured.
fn lines_needed(hwnd: HWND, font: HFONT, text: &str, width: i32, line_px: i32, least: u8) -> u8 {
    if width <= 0 || line_px <= 0 || text.is_empty() {
        return least;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the window's DC with the font selected and put back, released at once; the text
    // and the rectangle live for the call.
    let height = unsafe {
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return least;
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
        return least;
    }
    let lines = (height + line_px - 1) / line_px;
    u8::try_from(lines).unwrap_or(u8::MAX).max(least)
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
        unsafe { DeleteObject(font.handle as _) };
        FONTS_OWNED.fetch_sub(1, Ordering::SeqCst);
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
        tab: made.tab,
        status: made.status,
        close: made.close,
        empty: made.empty,
        pages: made.pages,
        texts: HashMap::new(),
        visible: HashMap::new(),
        version: 0,
        snapshot: None,
        rows: Vec::new(),
        selected: None,
        selected_row: None,
        page: 0,
    };
    let (font_handle, controls) = (gui.font.handle, gui.controls());
    GUI.with(|slot| *slot.borrow_mut() = Some(gui));
    LAID_OUT_DPI.store(dpi, Ordering::SeqCst);
    for control in controls {
        // SAFETY: our own control; the font outlives it (freed at the dialog's WM_NCDESTROY).
        unsafe { SendMessageW(control, WM_SETFONT, font_handle as WPARAM, 0) };
    }
    if let Some(plan) = with_gui(|gui| Plan {
        shows: gui.changed_visibility(),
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
    tab: HWND,
    empty: HWND,
    pages: Vec<Vec<PageRow>>,
    status: HWND,
    close: HWND,
}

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
    let null: HWND = std::ptr::null_mut();
    let mut pages = Vec::with_capacity(TABS.len());
    for (page_at, (tab_kind, _)) in TABS.iter().enumerate() {
        let mut rows = Vec::new();
        for (row_at, row) in model::rows(*tab_kind).iter().enumerate() {
            let id = |part| ids::page(page_at, row_at, part);
            let text = row.label.map(|key| t(lang, key)).unwrap_or_default();
            let made_row = match row.kind {
                RowKind::Header => PageRow {
                    label: null,
                    values: [
                        label(tab, &t(lang, Key::DialogColumnSaved), id(1), SS_ENDELLIPSIS)?,
                        label(
                            tab,
                            &t(lang, Key::DialogColumnApplied),
                            id(2),
                            SS_ENDELLIPSIS,
                        )?,
                    ],
                    holds_values: false,
                    second_name: null,
                },
                RowKind::Single => PageRow {
                    label: label(tab, &text, id(0), SS_ENDELLIPSIS)?,
                    values: [value(tab, id(1), 0)?, null],
                    holds_values: true,
                    second_name: null,
                },
                RowKind::Dual => {
                    // In this order: the label names the saved value (the first edit after it);
                    // the second value gets its own name, a static of no size just before it.
                    let caption = label(tab, &text, id(0), SS_ENDELLIPSIS)?;
                    let first = value(tab, id(1), 0)?;
                    let applied_name = fill(lang, Key::DialogAppliedOf, &[("field", &text)]);
                    let second_name = label(tab, &applied_name, id(3), 0)?;
                    PageRow {
                        label: caption,
                        values: [first, value(tab, id(2), 0)?],
                        holds_values: true,
                        second_name,
                    }
                }
                RowKind::Note(_) => PageRow {
                    label: label(tab, &text, id(0), 0)?,
                    values: [null, null],
                    holds_values: false,
                    second_name: null,
                },
            };
            rows.push(made_row);
        }
        pages.push(rows);
    }
    let empty = label(tab, "", ids::EMPTY, 0)?;
    let status = value(dialog, ids::STATUS, WS_VISIBLE)?;
    let close = made(child(
        dialog,
        button,
        &t(lang, Key::DialogClose),
        WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
        0,
        ids::CLOSE,
    ))?;
    Some(Made {
        list_label,
        list,
        tab,
        empty,
        pages,
        status,
        close,
    })
}

fn move_to(hwnd: HWND, rect: Rect) {
    // SAFETY: one of our own controls.
    unsafe { MoveWindow(hwnd, rect.x, rect.y, rect.w, rect.h, 1) };
}

/// Lays every control out for the window's client area and DPI now (`dialog_layout`).
fn relayout(dialog: HWND) {
    let Some((dpi, line_px, frame_controls, tab, list)) = with_gui(|gui| {
        (
            gui.dpi,
            gui.line_px,
            [gui.list_label, gui.list, gui.tab, gui.status, gui.close],
            gui.tab,
            gui.list,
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
        frame.tab,
        frame.status,
        frame.close,
    ]) {
        move_to(hwnd, rect);
    }
    // The page area of the tab control, in its own client coordinates (the pages' parent).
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
    // Each note as high as its text needs at this width and font (measured: a note is never cut,
    // whatever the language, the DPI or the text size; its rows' kind is the least).
    let Some((font, lang)) = with_gui(|gui| (gui.font.handle, gui.lang)) else {
        return;
    };
    let note_width = display.w - 2 * layout::scale(layout::PAGE_PADDING, dpi);
    let kinds: Vec<Vec<RowKind>> = TABS
        .iter()
        .map(|(tab_kind, _)| {
            model::rows(*tab_kind)
                .iter()
                .map(|row| match (row.kind, row.label) {
                    (RowKind::Note(least), Some(key)) => RowKind::Note(lines_needed(
                        dialog,
                        font,
                        &t(lang, key),
                        note_width,
                        line_px,
                        least,
                    )),
                    (kind, _) => kind,
                })
                .collect()
        })
        .collect();
    let moves = with_gui(|gui| {
        let mut moves = Vec::new();
        for (at, kinds) in kinds.iter().enumerate() {
            let rects = layout::page(display, gui.dpi, gui.line_px, kinds);
            for (row, rect) in gui.pages[at].iter().zip(rects) {
                if !row.label.is_null() {
                    moves.push((row.label, rect.label));
                }
                for (hwnd, place) in row.values.iter().zip(rect.values) {
                    if let (false, Some(place)) = (hwnd.is_null(), place) {
                        moves.push((*hwnd, place));
                    }
                }
            }
        }
        let pad = layout::scale(layout::PAGE_PADDING, gui.dpi);
        moves.push((
            gui.empty,
            Rect::new(
                display.x + pad,
                display.y + pad,
                display.w - 2 * pad,
                display.h - 2 * pad,
            ),
        ));
        moves
    })
    .unwrap_or_default();
    for (hwnd, rect) in moves {
        move_to(hwnd, rect);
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
    // SAFETY: our own window.
    unsafe { InvalidateRect(dialog, std::ptr::null(), 1) };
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
