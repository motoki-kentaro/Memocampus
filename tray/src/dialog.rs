//! The settings dialog's window (Issue #105, Slice 2C-2): an empty, modeless Win32 dialog made from
//! a template built in memory (`CreateDialogIndirectParamW`; no resource compiler, no other crate).
//! It runs in the tray's own message loop (`ui` passes its messages through `IsDialogMessageW`), so
//! there is no nested modal loop of its own. It is modal for the user: `ui` refuses every tray
//! operation from the request on until this window is seen destroyed (`uiflow::DialogFlow`).
//!
//! What this module decides: nothing. It makes the window, reports what happens to it and destroys
//! it when told. OK, Cancel, Esc and the close button only *ask* to close (`EVENT_CLOSE`); the UI
//! decides, and the window goes through `destroy`. Nothing here saves a file, changes a setting or
//! touches an approval: in this slice the dialog has no effect at all.
//!
//! Ownership and re-entry. The dialog procedure is called synchronously by Windows from inside
//! `CreateDialogIndirectParamW`, `DestroyWindow` and `IsDialogMessageW`. So it never borrows the UI
//! (or any `RefCell`): what it knows is in the atomics below, and what it tells the UI is posted to
//! the owner window (`WM_DIALOG_EVENT`, with the dialog's generation), never sent. That makes every
//! function here safe to call whether or not the UI is borrowed, and lets the UI tell the events of
//! an earlier dialog from a later one's. The window's resources are released by Windows when it is
//! destroyed (the template is copied at creation; the icon is a shared resource icon); its record
//! here is cleared at its `WM_NCDESTROY`, whatever destroyed it (us, or its owner going).
//!
//! What really happened to a generation's window is kept here too (review round 1, F-04), apart
//! from the reports: whether its creation has run, runs now, made it, failed, and whether it was
//! destroyed (`seen`). A report is only a reason for the UI to look; `seen` is what it looks at.

use crate::fault::{self, Fault};
use crate::i18n::{t, Key, Lang};
use crate::uiflow::DialogSeen;
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateDialogIndirectParamW, DestroyWindow, GetWindowLongPtrW, LoadIconW, PostMessageW,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, DLGTEMPLATE, GWLP_USERDATA,
    SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WM_NCDESTROY, WM_SETICON,
};

/// Posted to the owner (the tray's hidden window): `wparam` the generation, `lparam` an `EVENT_*`.
pub const WM_DIALOG_EVENT: u32 = WM_APP + 7;
/// The window of the generation was made (reported by the code that made it).
pub const EVENT_CREATED: isize = 1;
/// It could not be made.
pub const EVENT_CREATE_FAILED: isize = 2;
/// OK, Cancel, Esc or the close button: the user asks to close it.
pub const EVENT_CLOSE: isize = 3;
/// Its window was destroyed (`WM_NCDESTROY`).
pub const EVENT_DESTROYED: isize = 4;

pub const IDOK: usize = 1;
pub const IDCANCEL: usize = 2;
const ID_TEXT: u16 = 100;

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
/// `BN_CLICKED`: the only notification of OK and Cancel that closes the dialog.
const BN_CLICKED: usize = 0;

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

/// Whether a `WM_COMMAND` closes the dialog: OK or Cancel, clicked (`BN_CLICKED`; Enter and Esc
/// arrive as that through `IsDialogMessageW`). Any other notification of the buttons (focus,
/// double click, ...) does not.
pub fn is_close_command(wparam: WPARAM) -> bool {
    let (id, code) = (wparam & 0xFFFF, (wparam >> 16) & 0xFFFF);
    (id == IDOK || id == IDCANCEL) && code == BN_CLICKED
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
    let words = template(
        &t(lang, Key::DialogTitle),
        &t(lang, Key::DialogDescription),
        &t(lang, Key::DialogOk),
        &t(lang, Key::DialogCancel),
    );
    // A DWORD-aligned copy: the template's items are aligned relative to its start.
    let mut aligned = vec![0u32; words.len().div_ceil(2)];
    for (at, word) in words.iter().enumerate() {
        let shift = if at % 2 == 0 { 0 } else { 16 };
        aligned[at / 2] |= u32::from(*word) << shift;
    }
    // SAFETY: a complete template in memory that lives for the call (Windows copies it); the
    // procedure below borrows nothing; the owner is the tray's own window on this thread.
    let dialog = unsafe {
        CreateDialogIndirectParamW(
            GetModuleHandleW(std::ptr::null()),
            aligned.as_ptr() as *const DLGTEMPLATE,
            owner,
            Some(dialog_proc),
            generation as LPARAM,
        )
    };
    // A window destroyed inside its own creation stays recorded as destroyed.
    let outcome = if dialog.is_null() {
        ATTEMPT_FAILED
    } else {
        ATTEMPT_MADE
    };
    let _ = ATTEMPT.compare_exchange(ATTEMPT_RUNNING, outcome, Ordering::SeqCst, Ordering::SeqCst);
    if dialog.is_null() {
        return false;
    }
    // SAFETY: our own dialog; it may not get the foreground (Windows decides), which is harmless.
    unsafe { SetForegroundWindow(dialog) };
    true
}

/// Destroys the dialog of `generation` if it exists. Its `WM_NCDESTROY` reports the end; whether
/// it is gone is `!is_alive(generation)` afterwards, whatever this returned.
pub fn destroy(generation: u64) -> bool {
    if !is_alive(generation) || fault::take(Fault::DestroyWindowFail) {
        return false;
    }
    // SAFETY: our own dialog, on the thread that made it; its procedure borrows nothing.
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
/// `IsDialogMessageW` and `DispatchMessageW`: it only reads and writes the atomics of this module and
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
            1 // the default focus (OK)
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
        WM_NCDESTROY => {
            // SAFETY: still readable during WM_NCDESTROY.
            let generation = unsafe { GetWindowLongPtrW(dialog, GWLP_USERDATA) } as u64;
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

// The template (classic `DLGTEMPLATE`), in dialog units.
const DS_SETFONT: u32 = 0x40;
const DS_MODALFRAME: u32 = 0x80;
const DS_CENTER: u32 = 0x0800;
const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_GROUP: u32 = 0x0002_0000;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const BS_PUSHBUTTON: u32 = 0;
const BS_DEFPUSHBUTTON: u32 = 1;
const SS_LEFT: u32 = 0;
const BUTTON: u16 = 0x0080;
const STATIC: u16 = 0x0082;
pub const DIALOG_STYLE: u32 =
    WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | DS_MODALFRAME | DS_SETFONT | DS_CENTER;
/// The font of this slice's minimal dialog; the real font and DPI handling are Slice 2C-3's.
const FONT: &str = "MS Shell Dlg";
const FONT_POINTS: u16 = 9;

fn push_text(words: &mut Vec<u16>, text: &str) {
    words.extend(text.encode_utf16());
    words.push(0);
}

fn push_u32(words: &mut Vec<u16>, value: u32) {
    words.push(value as u16);
    words.push((value >> 16) as u16);
}

struct Item<'a> {
    style: u32,
    rect: [i16; 4],
    id: u16,
    class: u16,
    text: &'a str,
}

/// The dialog's template as 16-bit words, and where each item starts (always on a DWORD, as
/// Windows requires): a description, OK (the default) and Cancel.
pub fn template_items(title: &str, text: &str, ok: &str, cancel: &str) -> (Vec<u16>, Vec<usize>) {
    let items = [
        Item {
            style: WS_CHILD | WS_VISIBLE | SS_LEFT,
            rect: [7, 7, 246, 48],
            id: ID_TEXT,
            class: STATIC,
            text,
        },
        Item {
            style: WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_GROUP | BS_DEFPUSHBUTTON,
            rect: [149, 62, 50, 14],
            id: IDOK as u16,
            class: BUTTON,
            text: ok,
        },
        Item {
            style: WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON,
            rect: [203, 62, 50, 14],
            id: IDCANCEL as u16,
            class: BUTTON,
            text: cancel,
        },
    ];
    let mut words = Vec::new();
    push_u32(&mut words, DIALOG_STYLE);
    push_u32(&mut words, WS_EX_APPWINDOW);
    words.push(items.len() as u16);
    for value in [0i16, 0, 260, 83] {
        words.push(value as u16);
    }
    words.push(0); // no menu
    words.push(0); // the standard dialog class
    push_text(&mut words, title);
    words.push(FONT_POINTS);
    push_text(&mut words, FONT);
    let mut starts = Vec::new();
    for item in items {
        if words.len() % 2 == 1 {
            words.push(0);
        }
        starts.push(words.len());
        push_u32(&mut words, item.style);
        push_u32(&mut words, 0);
        for value in item.rect {
            words.push(value as u16);
        }
        words.push(item.id);
        words.push(0xFFFF);
        words.push(item.class);
        push_text(&mut words, item.text);
        words.push(0); // no creation data
    }
    (words, starts)
}

pub fn template(title: &str, text: &str, ok: &str, cancel: &str) -> Vec<u16> {
    template_items(title, text, ok, cancel).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_at(words: &[u16], at: usize) -> (String, usize) {
        let end = at + words[at..].iter().position(|w| *w == 0).unwrap();
        (String::from_utf16(&words[at..end]).unwrap(), end + 1)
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
    fn no_window_of_another_generation_is_destroyed_raised_or_counted_alive() {
        // No dialog window exists in the unit tests: no generation is alive, and nothing is
        // destroyed or raised for any.
        for generation in [0, 1, 2, u64::MAX] {
            assert!(!is_alive(generation));
            assert!(!destroy(generation));
            assert!(!front(generation));
        }
        assert_eq!(current_generation(), None);
        assert!(!destroy_current());
    }

    #[test]
    fn only_a_click_of_ok_or_cancel_closes_the_dialog() {
        let with = |id: usize, code: usize| id | (code << 16);
        assert!(is_close_command(with(IDOK, BN_CLICKED)));
        assert!(is_close_command(with(IDCANCEL, BN_CLICKED)));
        // Other notifications of the same buttons: an accelerator's 1, BN_DBLCLK 5, BN_SETFOCUS 6,
        // BN_KILLFOCUS 7.
        for code in [1, 5, 6, 7, 0xFFFF] {
            assert!(!is_close_command(with(IDOK, code)), "{code}");
            assert!(!is_close_command(with(IDCANCEL, code)), "{code}");
        }
        // Other controls (the description), clicked.
        for id in [0, 3, ID_TEXT as usize, 0xFFFF] {
            assert!(!is_close_command(with(id, BN_CLICKED)), "{id}");
        }
    }

    #[test]
    fn the_template_holds_the_texts_and_three_dword_aligned_items() {
        for lang in [Lang::Ja, Lang::En] {
            let (title, body) = (t(lang, Key::DialogTitle), t(lang, Key::DialogDescription));
            let (ok, cancel) = (t(lang, Key::DialogOk), t(lang, Key::DialogCancel));
            let (words, starts) = template_items(&title, &body, &ok, &cancel);
            let style = u32::from(words[0]) | (u32::from(words[1]) << 16);
            assert_eq!(style, DIALOG_STYLE);
            assert_ne!(style & DS_SETFONT, 0, "the font follows the title");
            assert_eq!(words[4], 3, "three items");
            assert_eq!((words[9], words[10]), (0, 0), "no menu, the dialog class");
            let (shown, next) = text_at(&words, 11);
            assert_eq!(shown, title);
            assert_eq!(words[next], FONT_POINTS);
            assert_eq!(text_at(&words, next + 1).0, FONT);
            assert_eq!(starts.len(), 3);
            let mut seen = Vec::new();
            for start in starts {
                assert_eq!(start % 2, 0, "items start on a DWORD");
                let id = words[start + 8];
                assert_eq!(words[start + 9], 0xFFFF, "a predefined class");
                let (label, _) = text_at(&words, start + 11);
                seen.push((id, label));
            }
            assert_eq!(
                seen,
                [
                    (ID_TEXT, body.clone()),
                    (IDOK as u16, ok.clone()),
                    (IDCANCEL as u16, cancel.clone())
                ]
            );
        }
    }
}
