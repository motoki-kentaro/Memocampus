//! `--selftest-scenario gui` (Issue #105, Slice 2C-3): the settings dialog's contents, driven the
//! way a person does (keys posted to its controls, the window resized) and read back from its
//! controls (their texts, the list's rows, the focus, what is visible). Runs in an isolated tray
//! with stand-in servers, like every self-test; nothing outside the test's own directory and
//! registry key is touched. A DPI change is simulated with the message Windows sends
//! (`WM_DPICHANGED`): moving a window between real monitors is the person's acceptance test.
//!
//! With no instance configured it checks the empty dialog; with at least two (the first two as
//! "A" and "B", both started with the tray) the full run.

use super::{
    append_log, stepper, terminate, wait_until, Msg, Probes, Wake, DIALOG_CLOSED, DIALOG_OPEN,
    WM_DIALOG_REFRESH,
};
use crate::admin::{AdminOutcome, AdminReport, AdminResult, ApprovalEffect, VaultMode};
use crate::dialog::{self, ids};
use crate::dialog_layout::{self as layout};
use crate::fault::{self, Fault};
use crate::i18n::{fill, t, Key, Lang};
use crate::manager::Hold;
use crate::settings;
use crate::state::ServerState;
use crate::view::Action;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Controls::{
    LVITEMW, LVM_GETITEMCOUNT, LVM_GETITEMTEXTW, LVM_GETNEXTITEM, TCM_GETCURSEL, TCM_GETITEMCOUNT,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetGUIThreadInfo, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SendMessageW, SetWindowPos, GUITHREADINFO, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, WM_COMMAND, WM_DPICHANGED, WM_KEYDOWN, WM_NEXTDLGCTL, WM_SETTEXT,
};

/// What the whole process's GDI count may move by without a leak of the dialog (see the steps).
const GDI_SLACK: u32 = 2;

fn dpi_gdi_checks(before: u32, first_settled: Option<u32>, rounds: &[u32]) -> (bool, bool) {
    let Some(settled) = first_settled else {
        return (false, false);
    };
    let first_ok = settled <= before + GDI_SLACK;
    let later_ok = first_ok && rounds.len() == 5 && rounds[4] <= settled + GDI_SLACK;
    (first_ok, later_ok)
}

#[test]
fn the_first_dpi_peak_does_not_raise_the_later_gdi_limit() {
    for (immediate, settled, later, expected) in [
        (83, 83, 83, (true, true)),
        (86, 83, 85, (true, true)),
        (86, 83, 86, (true, false)),
        (86, 83, 88, (true, false)),
        (86, 86, 86, (false, false)),
    ] {
        let rounds = [immediate, settled, settled, settled, later];
        assert_eq!(dpi_gdi_checks(83, Some(settled), &rounds), expected);
    }
}

const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_RIGHT: usize = 0x27;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_DOWN: usize = 0x28;
const VK_PRIOR: usize = 0x21;
const VK_NEXT: usize = 0x22;

/// What a control shows (its thread answers `WM_GETTEXT`).
pub(super) fn text_of(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buffer = vec![0u16; 8192];
    // SAFETY: a control of this process; the buffer lives for the call.
    let length = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

/// The list of the dialog shown now.
fn list_of_current() -> HWND {
    dialog::control(ids::LIST)
}

pub(super) fn visible(hwnd: HWND) -> bool {
    // SAFETY: a query about a window.
    !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0
}

fn enabled(hwnd: HWND) -> bool {
    !hwnd.is_null() && unsafe { IsWindowEnabled(hwnd) } != 0
}

pub(super) fn post(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    // SAFETY: a message posted to one of the dialog's own windows; nothing waits.
    !hwnd.is_null() && unsafe { PostMessageW(hwnd, message, wparam, lparam) } != 0
}

pub(super) fn list_count(list: HWND) -> usize {
    if list.is_null() {
        return 0;
    }
    // SAFETY: a query to the dialog's list view (answered by its thread).
    unsafe { SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) as usize }
}

pub(super) fn cell(list: HWND, row: usize, column: i32) -> String {
    if list.is_null() {
        return String::new();
    }
    let mut buffer = vec![0u16; 512];
    let item = LVITEMW {
        iSubItem: column,
        pszText: buffer.as_mut_ptr(),
        cchTextMax: buffer.len() as i32,
        ..Default::default()
    };
    // SAFETY: a query to the dialog's list view with an item and buffer of this process that
    // live for the call (the list view's thread writes into them before the call returns).
    let length = unsafe { SendMessageW(list, LVM_GETITEMTEXTW, row, &item as *const _ as LPARAM) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

pub(super) fn selected(list: HWND) -> Option<usize> {
    if list.is_null() {
        return None;
    }
    // SAFETY: a query to the dialog's list view.
    let row = unsafe {
        SendMessageW(
            list,
            LVM_GETNEXTITEM,
            usize::MAX,
            0x2, /* LVNI_SELECTED */
        )
    };
    usize::try_from(row).ok()
}

pub(super) fn page_of(tab: HWND) -> isize {
    // SAFETY: a query to the dialog's tab control.
    unsafe { SendMessageW(tab, TCM_GETCURSEL, 0, 0) }
}

/// The active window of the dialog's thread (its dialog when Windows let it be activated).
fn active() -> HWND {
    let dialog = dialog::current();
    // SAFETY: queries about the dialog's thread; the struct is ours.
    unsafe {
        let thread = GetWindowThreadProcessId(dialog, std::ptr::null_mut());
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(thread, &mut info) == 0 {
            return std::ptr::null_mut();
        }
        info.hwndActive
    }
}

/// Whether the dialog's first focus is on `control`: the thread's real focus while the dialog is
/// the active window (it is, unless another program holds the foreground: Windows then does not
/// activate it, e.g. with other test trays running beside this one), else the control the dialog
/// put it on. Logs which of the two was checked.
fn first_focus_on(control: HWND, note: &dyn Fn(&str)) -> bool {
    let checked_active = wait_until(&|| active() == dialog::current(), 3);
    let on = if checked_active {
        wait_until(&|| focus() == control, 5)
    } else {
        dialog::first_focus() == control
    };
    note(&format!(
        "first_focus checked={} active={checked_active} on_control={on}",
        if checked_active { "real" } else { "fallback" }
    ));
    on
}

/// Whether a text's whole text fits its control (review round 1, S2C3-05). UAT-11-B1: a note (and
/// a single row's value) is a read-only edit that wraps (a word longer than the line too): the
/// edit itself says whether its first line is the first shown and its last character's line ends
/// inside it. A static (a label, a header's title) is measured as the static wraps it, with its
/// own font and width.
fn note_fits(hwnd: HWND) -> bool {
    if hwnd.is_null() || text_of(hwnd).is_empty() {
        return false;
    }
    if class_of(hwnd).eq_ignore_ascii_case("edit") {
        dialog::shows_whole(hwnd)
    } else {
        static_fits(hwnd)
    }
}

/// A window's class name.
fn class_of(hwnd: HWND) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut name = [0u16; 64];
    // SAFETY: a query about a window into a buffer of ours, of the length given.
    let length = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
    String::from_utf16_lossy(&name[..length.max(0) as usize])
}

/// Whether a static's whole text fits it, as it wraps it (a word wider than the static, which it
/// would cut, does not fit).
fn static_fits(hwnd: HWND) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        DrawTextW, GetDC, ReleaseDC, SelectObject, DT_CALCRECT, DT_EXPANDTABS, DT_NOPREFIX,
        DT_WORDBREAK,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_GETFONT;
    let text: Vec<u16> = text_of(hwnd).encode_utf16().collect();
    let mut client = RECT::default();
    // SAFETY: questions about one of the dialog's controls; its DC is released at once, the font
    // selected into it put back.
    unsafe {
        GetClientRect(hwnd, &mut client);
        let font = SendMessageW(hwnd, WM_GETFONT, 0, 0);
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return false;
        }
        let before = SelectObject(dc, font as _);
        let mut needed = RECT {
            left: 0,
            top: 0,
            right: client.right,
            bottom: 0,
        };
        let height = DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut needed,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EXPANDTABS,
        );
        SelectObject(dc, before);
        ReleaseDC(hwnd, dc);
        !text.is_empty() && height > 0 && height <= client.bottom && needed.right <= client.right
    }
}

/// UAT-11-B2: a control's rectangle in the page area's client coordinates, and whether it lies
/// wholly inside that area (shown whole, not scrolled out of it).
fn in_page_area(control: HWND) -> bool {
    use windows_sys::Win32::Graphics::Gdi::MapWindowPoints;
    let host = dialog::control(ids::PAGES);
    if control.is_null() || host.is_null() {
        return false;
    }
    let (mut rect, mut area) = (RECT::default(), RECT::default());
    // SAFETY: queries about the dialog's windows; the points are ours.
    unsafe {
        GetWindowRect(control, &mut rect);
        GetClientRect(host, &mut area);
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
        corners[0].x >= 0
            && corners[0].y >= 0
            && corners[1].x <= area.right
            && corners[1].y <= area.bottom
            && corners[1].y > corners[0].y
    }
}

/// UAT-11-B2: whether the page area shows Windows' vertical scroll bar now.
fn page_scroll_bar_shown() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, WS_VSCROLL};
    let host = dialog::control(ids::PAGES);
    // SAFETY: a query about the dialog's window.
    !host.is_null() && unsafe { GetWindowLongPtrW(host, GWL_STYLE) } as u32 & WS_VSCROLL != 0
}

/// A scroll-bar request to the page area, as its scroll bar sends it (handled on the UI thread).
fn page_scroll_request(request: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_VSCROLL;
    let host = dialog::control(ids::PAGES);
    // SAFETY: a message to the dialog's page area.
    !host.is_null() && unsafe { SendMessageW(host, WM_VSCROLL, request as WPARAM, 0) } == 0
}

/// UAT-11-B2: the page shown scrolls exactly when its content is taller than its area (the scroll
/// bar shown only then, AC-11); when it does, its end brings `last` whole into the area, the wheel
/// moves it back, its start brings `first` whole into it again. (whether all held, whether the
/// page scrolled at all at this size: a page that fits checks only that no bar is shown.)
fn page_scrolls_as_needed(first: HWND, last: HWND) -> (bool, bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SB_BOTTOM, SB_TOP, WM_MOUSEWHEEL};
    let settled = wait_until(&|| dialog::page_scroll().is_some(), 5);
    let Some((_, view, content)) = dialog::page_scroll() else {
        return (false, false);
    };
    let needed = content > view;
    if !settled || page_scroll_bar_shown() != needed {
        return (false, needed);
    }
    if !needed {
        return (in_page_area(first) && in_page_area(last), false);
    }
    let end = content - view;
    let bottom = page_scroll_request(SB_BOTTOM as u32)
        && wait_until(
            &|| dialog::page_scroll().is_some_and(|(at, _, _)| at == end),
            5,
        )
        && in_page_area(last);
    let host = dialog::control(ids::PAGES);
    // One notch of the wheel away from the user: up the page.
    // SAFETY: a message to the dialog's page area.
    let wheel = !host.is_null()
        && unsafe { SendMessageW(host, WM_MOUSEWHEEL, (120usize) << 16, 0) } == 0
        && wait_until(
            &|| dialog::page_scroll().is_some_and(|(at, _, _)| at < end),
            5,
        );
    let top = page_scroll_request(SB_TOP as u32)
        && wait_until(
            &|| dialog::page_scroll().is_some_and(|(at, _, _)| at == 0),
            5,
        )
        && in_page_area(first);
    (bottom && wheel && top, true)
}

/// UAT11-02 / UAT11-04 (self-test): with the window's state changed by `apply`, a command to
/// Execute (posted whatever the button's state) carries nothing out (`nothing` still holds a
/// moment after it); put back by `undo`, the confirmation is shown and can be carried out again
/// (`shown_again`). Undone whether or not the rest held.
fn refused_while(
    apply: &dyn Fn() -> bool,
    click: &dyn Fn() -> bool,
    nothing: &dyn Fn() -> bool,
    undo: &dyn Fn() -> bool,
    shown_again: &dyn Fn() -> bool,
) -> bool {
    let applied = apply();
    let clicked = applied && click();
    std::thread::sleep(Duration::from_millis(500));
    let nothing_done = nothing();
    let undone = undo();
    applied && clicked && nothing_done && undone && shown_again()
}

/// Shows, hides, minimizes or restores one of the dialog's windows (as `ShowWindow`'s `command`).
fn show_window(hwnd: HWND, command: i32) -> bool {
    // SAFETY: one of the dialog's own windows.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, command) };
    !hwnd.is_null()
}

/// The tab control's selected tab set to `page` without its notifications (the dialog's own page
/// stays): the tab control shows another page than the dialog keeps.
fn select_tab_quietly(tab: HWND, page: usize) -> bool {
    use windows_sys::Win32::UI::Controls::TCM_SETCURSEL;
    // SAFETY: a message to the dialog's own tab control.
    unsafe { SendMessageW(tab, TCM_SETCURSEL, page, 0) };
    page_of(tab) == page as isize
}

/// A control's font now, and set to `font` (not repainted).
fn font_of(hwnd: HWND) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_GETFONT;
    // SAFETY: a question to one of the dialog's own controls.
    unsafe { SendMessageW(hwnd, WM_GETFONT, 0, 0) }
}

fn set_font(hwnd: HWND, font: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_SETFONT;
    // SAFETY: a message to one of the dialog's own controls; the font outlives it (a stock one, or
    // the dialog's own, put back).
    unsafe { SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 0) };
    font_of(hwnd) == font
}

/// A twin of `font`: another font object made from the same description (the same face and size,
/// so the same lines), never the dialog's own; deleted with `delete_font`. 0 when none is made.
fn twin_font(font: isize) -> isize {
    use windows_sys::Win32::Graphics::Gdi::{CreateFontIndirectW, GetObjectW, LOGFONTW};
    if font == 0 {
        return 0;
    }
    // SAFETY: a zeroed LOGFONTW filled by Windows from the font; the new font is this test's.
    unsafe {
        let mut description: LOGFONTW = std::mem::zeroed();
        let size = std::mem::size_of::<LOGFONTW>() as i32;
        if GetObjectW(font as _, size, &mut description as *mut LOGFONTW as _) != size {
            return 0;
        }
        CreateFontIndirectW(&description) as isize
    }
}

fn delete_font(font: isize) -> bool {
    use windows_sys::Win32::Graphics::Gdi::DeleteObject;
    // SAFETY: a font this test made (`twin_font`), used by no control any more.
    font != 0 && unsafe { DeleteObject(font as _) } != 0
}

/// The control with the keyboard focus in the dialog's thread.
pub(super) fn focus() -> HWND {
    let dialog = dialog::current();
    // SAFETY: queries about the dialog's thread; the struct is ours.
    unsafe {
        let thread = GetWindowThreadProcessId(dialog, std::ptr::null_mut());
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(thread, &mut info) == 0 {
            return std::ptr::null_mut();
        }
        info.hwndFocus
    }
}

/// UAT-06-B2: the window a mouse click at the middle of `control` is for, found from the dialog
/// down through its children as Windows finds it (`ChildWindowFromPointEx`, passing over hidden,
/// disabled and transparent windows: a disabled window takes what is inside it, as with
/// `WindowFromPoint`). Independent of other windows on the desktop; it shows the window hierarchy
/// and its enabled states, never that a physical click is delivered (the PO's test does).
fn hit_at_middle(control: HWND) -> HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ChildWindowFromPointEx, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT,
    };
    let dialog = dialog::current();
    let mut rect = RECT::default();
    // SAFETY: a query about one of the dialog's controls into a struct of ours.
    if control.is_null() || dialog.is_null() || unsafe { GetWindowRect(control, &mut rect) } == 0 {
        return std::ptr::null_mut();
    }
    let screen = POINT {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    };
    let mut at = dialog;
    // Never deeper than the dialog's windows go (a cycle is not expected; this bounds it).
    for _ in 0..8 {
        let mut point = screen;
        // SAFETY: queries about the dialog's own windows; the point is ours.
        let child = unsafe {
            ScreenToClient(at, &mut point);
            ChildWindowFromPointEx(
                at,
                point,
                CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
            )
        };
        if child.is_null() || child == at {
            return at;
        }
        at = child;
    }
    at
}

/// UAT-06-B2: `control` can take a click: it and every window it is in up to the dialog are
/// enabled, the hit test at its middle finds it, and it answers that point as its client area.
fn reachable(control: HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetParent, HTCLIENT, WM_NCHITTEST};
    let dialog = dialog::current();
    let mut at = control;
    let mut chain_enabled = !control.is_null() && !dialog.is_null();
    while chain_enabled && at != dialog {
        chain_enabled = enabled(at);
        // SAFETY: a query about one of the dialog's windows.
        at = unsafe { GetParent(at) };
        chain_enabled &= !at.is_null();
    }
    chain_enabled &= enabled(dialog);
    let mut rect = RECT::default();
    // SAFETY: a query about the control into a struct of ours, then a hit-test question to it
    // (answered by its thread).
    let client = chain_enabled
        && unsafe { GetWindowRect(control, &mut rect) } != 0
        && unsafe {
            let x = ((rect.left + rect.right) / 2) as i16 as u16 as isize;
            let y = ((rect.top + rect.bottom) / 2) as i16 as u16 as isize;
            SendMessageW(control, WM_NCHITTEST, 0, x | (y << 16))
        } == HTCLIENT as isize;
    client && hit_at_middle(control) == control
}

/// UAT-06-B2: a click on tab `page` of the dialog's tab control, as its own mouse handling gets
/// it (a press and release at the tab's middle): the tab control asks the dialog first
/// (`TCN_SELCHANGING`), then moves its selection. A message to the tab control: never evidence
/// that a physical click is delivered.
fn click_tab(page: usize) -> bool {
    use windows_sys::Win32::UI::Controls::TCM_GETITEMRECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP};
    let tab = dialog::control(ids::TAB);
    let mut rect = RECT::default();
    // SAFETY: a query to the dialog's tab control into a struct of this process (written before
    // the call returns).
    let got = !tab.is_null()
        && unsafe { SendMessageW(tab, TCM_GETITEMRECT, page, &mut rect as *mut RECT as LPARAM) }
            != 0;
    let at = (((rect.left + rect.right) / 2) as u16 as isize)
        | ((((rect.top + rect.bottom) / 2) as u16 as isize) << 16);
    got && post(tab, WM_LBUTTONDOWN, 0x1 /* MK_LBUTTON */, at) && post(tab, WM_LBUTTONUP, 0, at)
}

/// UAT-06-B2: the dialog's shown windows whose text has the mnemonic `letter` ("&b" or "&B").
fn shown_with_mnemonic(letter: char) -> Vec<HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumChildWindows;
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: the vector `shown_with_mnemonic` passes, alive for the enumeration.
        let found = unsafe { &mut *(found as *mut Vec<HWND>) };
        found.push(hwnd);
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: an enumeration of the dialog's own windows into a vector that outlives it.
    unsafe {
        EnumChildWindows(
            dialog::current(),
            Some(each),
            &mut all as *mut Vec<HWND> as LPARAM,
        )
    };
    let lower = format!("&{}", letter.to_ascii_lowercase());
    let upper = format!("&{}", letter.to_ascii_uppercase());
    all.into_iter()
        .filter(|hwnd| {
            let text = text_of(*hwnd);
            visible(*hwnd) && (text.contains(&lower) || text.contains(&upper))
        })
        .collect()
}

/// A control's rectangle in the dialog's client coordinates.
fn client_rect_of(control: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: queries about the dialog's windows; the points are ours.
    unsafe {
        GetWindowRect(control, &mut rect);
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
        for corner in &mut corners {
            ScreenToClient(dialog::current(), corner);
        }
        RECT {
            left: corners[0].x,
            top: corners[0].y,
            right: corners[1].x,
            bottom: corners[1].y,
        }
    }
}

/// The dialog window's size, frame included.
fn window_size() -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: a query about the dialog's window.
    unsafe { GetWindowRect(dialog::current(), &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// The work area (left, top, width, height) of the monitor with the smallest one, when it is
/// smaller than `window` (the dialog's normal minimum window) in either direction.
fn smaller_work_area(window: (i32, i32)) -> Option<RECT> {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    unsafe extern "system" fn each(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        found: LPARAM,
    ) -> i32 {
        // SAFETY: `found` is the vector passed below, alive for the call; the struct is ours.
        unsafe {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                (*(found as *mut Vec<RECT>)).push(info.rcWork);
            }
        }
        1
    }
    let mut areas: Vec<RECT> = Vec::new();
    // SAFETY: enumerates the monitors into a vector of ours; questions only.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(each),
            &mut areas as *mut Vec<RECT> as LPARAM,
        )
    };
    areas
        .into_iter()
        .filter(|a| a.right - a.left < window.0 || a.bottom - a.top < window.1)
        .min_by_key(|a| (a.right - a.left) * (a.bottom - a.top))
}

/// Moves the dialog's own window (only its position) to `x`, `y`.
fn move_dialog(x: i32, y: i32) -> bool {
    // SAFETY: the dialog's own window, moved as a person's drag would.
    unsafe {
        SetWindowPos(
            dialog::current(),
            std::ptr::null_mut(),
            x,
            y,
            0,
            0,
            0x0001 /* SWP_NOSIZE */ | SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

/// The size of the work area of the monitor the dialog is on, as Windows reports it.
fn monitor_work_area() -> Option<(i32, i32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    // SAFETY: questions about the dialog's monitor; the struct is ours.
    unsafe {
        let monitor = MonitorFromWindow(dialog::current(), MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        (!monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0).then(|| {
            (
                info.rcWork.right - info.rcWork.left,
                info.rcWork.bottom - info.rcWork.top,
            )
        })
    }
}

fn client_size() -> (i32, i32) {
    let mut client = RECT::default();
    // SAFETY: a query about the dialog's window.
    unsafe { GetClientRect(dialog::current(), &mut client) };
    (client.right, client.bottom)
}

/// The frame is laid out as `dialog_layout` says for the client size and DPI now: OK, Cancel and
/// Apply at the bottom right inside the margins (Slice 2C-4), the list at the left margin, the tab
/// control to the right edge.
fn laid_out(dpi: u32) -> bool {
    let (width, height) = client_size();
    let margin = layout::scale(layout::MARGIN, dpi);
    let gap = layout::scale(layout::GAP, dpi);
    let apply = client_rect_of(dialog::control(ids::APPLY));
    let close = client_rect_of(dialog::control(ids::CLOSE));
    let ok = client_rect_of(dialog::control(ids::OK));
    let list = client_rect_of(dialog::control(ids::LIST));
    let tab = client_rect_of(dialog::control(ids::TAB));
    apply.right == width - margin
        && apply.bottom == height - margin
        && close.right == apply.left - gap
        && ok.right == close.left - gap
        && close.bottom == height - margin
        && list.left == margin
        && list.right - list.left == layout::scale(layout::LIST_WIDTH, dpi)
        && tab.right == width - margin
        && tab.left == list.right + layout::scale(layout::GAP, dpi)
}

fn resize(width: i32, height: i32) -> bool {
    // SAFETY: the dialog's own window, resized as a person's drag would.
    unsafe {
        SetWindowPos(
            dialog::current(),
            std::ptr::null_mut(),
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

/// What Windows sends when the window's monitor DPI changes: the new DPI and the rectangle it
/// suggests (the current one, scaled from `from` to `to`). (A dialog procedure's answer is not the
/// message's result, so nothing is read from it.)
pub(super) fn dpi_changed(from: u32, to: u32) {
    let dialog = dialog::current();
    let mut rect = RECT::default();
    // SAFETY: a query about the dialog's window, then the message sent to it (handled by its
    // thread) with a rectangle that lives for the call.
    unsafe {
        GetWindowRect(dialog, &mut rect);
        let scaled = |v: i32| (i64::from(v) * i64::from(to) / i64::from(from.max(1))) as i32;
        let suggested = RECT {
            left: rect.left,
            top: rect.top,
            right: rect.left + scaled(rect.right - rect.left),
            bottom: rect.top + scaled(rect.bottom - rect.top),
        };
        SendMessageW(
            dialog,
            WM_DPICHANGED,
            (to | (to << 16)) as WPARAM,
            &suggested as *const RECT as LPARAM,
        );
    }
}

pub(super) fn run(wake: Wake, log: Option<PathBuf>, app_dir: PathBuf, probes: Arc<Probes>) -> bool {
    let note = |text: &str| append_log(&log, &format!("selftest {text}"));
    let mut step = stepper(log.clone());
    let mut ok = true;
    let lang = Lang::detect();
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || {
        phase() == DIALOG_OPEN
            && !dialog::current().is_null()
            && !dialog::control(ids::LIST).is_null()
    };
    let dialog_gone =
        || phase() == DIALOG_CLOSED && dialog::current().is_null() && dialog::windows_alive() == 0;
    let open = || {
        wake.send(Msg::Act(Action::OpenSettingsDialog));
        wait_until(&dialog_open, 10)
    };
    let revision = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.revision)
    };
    ok &= step(
        "gui_operations_thread_started",
        wait_until(&|| revision().is_some(), 15),
    );
    // The manifest took effect in this process (the executable's resource is checked by
    // `tests/exe_icon.rs`). Only an MSVC build embeds it (`build.rs`).
    if cfg!(target_env = "msvc") {
        ok &= step(
            "gui_manifest_in_effect_per_monitor_v2_and_common_controls_6",
            dialog::per_monitor_v2() == Some(true) && dialog::common_controls_major() == Some(6),
        );
    }
    let Ok(on_disk) = settings::load(&app_dir) else {
        step("gui_settings_readable", false);
        wake.send(Msg::Quit);
        return false;
    };
    let fonts_before = dialog::fonts_owned();

    if on_disk.instances.is_empty() {
        // No instance: the empty state, no details of anything, the focus on Close.
        ok &= step("gui_empty_dialog_opens", open());
        let (list, empty) = (dialog::control(ids::LIST), dialog::control(ids::EMPTY));
        let status = dialog::control(ids::STATUS);
        ok &= step(
            "gui_empty_state_is_shown_and_no_details",
            wait_until(
                &|| {
                    list_count(list) == 0
                        && visible(empty)
                        && text_of(empty) == t(lang, Key::NoInstances)
                },
                5,
            ) && !visible(dialog::control(ids::page(0, 1, 1)))
                && !visible(dialog::control(ids::page(2, 1, 1)))
                && wait_until(&|| text_of(status).contains(&t(lang, Key::NoInstances)), 5)
                && first_focus_on(dialog::control(ids::CLOSE), &note),
        );
        note(&format!(
            "empty_state list={} empty_visible={} status={:?} focus_on_close={} focus={:?} active_is_dialog={} active={:?}",
            list_count(list),
            visible(empty),
            text_of(status),
            focus() == dialog::control(ids::CLOSE),
            focus(),
            active() == dialog::current(),
            active()
        ));
        ok &= step(
            "gui_empty_dialog_closes_with_escape",
            post(dialog::control(ids::CLOSE), WM_KEYDOWN, VK_ESCAPE, 0)
                && wait_until(&dialog_gone, 10)
                && dialog::fonts_owned() == fonts_before,
        );
        wake.send(Msg::Quit);
        return ok;
    }
    if on_disk.instances.len() < 2 {
        step("gui_two_instances_configured", false);
        wake.send(Msg::Quit);
        return false;
    }
    let (a, b) = (on_disk.instances[0].clone(), on_disk.instances[1].clone());
    let statuses = || probes.statuses.lock().unwrap().clone();
    let status_of = |id: &str| statuses().into_iter().find(|s| s.id == id);
    let state_of = |id: &str| status_of(id).map(|s| s.snapshot.state);
    let pid_of = |id: &str| status_of(id).and_then(|s| s.snapshot.pid);
    ok &= step(
        "gui_both_running",
        wait_until(
            &|| {
                state_of(&a.id) == Some(ServerState::Running)
                    && state_of(&b.id) == Some(ServerState::Running)
            },
            25,
        ),
    );
    // UAT11-03: the process's GDI objects at each section of the DPI measurement, from before the
    // dialog is shown (logged with the rounds' counts below; the gate itself is unchanged).
    let gdi_before_open = (dialog::gdi_objects(), dialog::fonts_owned());
    // Before the dialog (operations are refused while it is shown): A's port and description
    // change in the file, its server keeps what it was started with; B's target moves (held).
    let old_port = a.listen_port;
    let new_port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .unwrap_or(old_port.wrapping_add(100));
    let mut edited = on_disk.clone();
    edited.instances[0].listen_port = new_port;
    edited.instances[0].description = Some("R&D notes".into());
    edited.instances[1].vault_path = format!("{}.moved", b.vault_path);
    let saved = settings::save(&app_dir, &edited).is_ok();
    wake.send(Msg::Act(Action::Reload));
    ok &= step(
        "gui_file_edited_before_the_dialog",
        saved
            && wait_until(
                &|| {
                    status_of(&a.id).is_some_and(|s| s.restart_needed)
                        && status_of(&b.id).is_some_and(|s| {
                            s.hold == Some(Hold::TargetChanged)
                                && s.snapshot.state == ServerState::Stopped
                        })
                },
                25,
            ),
    );
    let file_before = std::fs::read(settings::path(&app_dir)).ok();

    ok &= step("gui_opens", open());
    let (list, tab) = (dialog::control(ids::LIST), dialog::control(ids::TAB));
    let general = |row: usize, part: usize| dialog::control(ids::page(0, row, part));
    let access = |row: usize, part: usize| dialog::control(ids::page(1, row, part));
    let connect = |row: usize, part: usize| dialog::control(ids::page(2, row, part));
    let generation = dialog::current_generation();
    ok &= step(
        "gui_every_control_is_made_with_one_font_of_its_own",
        [
            ids::LIST_LABEL,
            ids::LIST,
            ids::TAB,
            ids::STATUS,
            ids::CLOSE,
            ids::EMPTY,
            ids::OK,
            ids::APPLY,
            ids::ADD,
            ids::DISCARD,
            ids::NOTICE,
        ]
        .iter()
        .all(|id| !dialog::control(*id).is_null())
            // SAFETY: a query to the dialog's tab control.
            && unsafe { SendMessageW(tab, TCM_GETITEMCOUNT, 0, 0) } == 3
            && text_of(dialog::control(ids::CLOSE)) == t(lang, Key::DialogCancel)
            && text_of(dialog::control(ids::OK)) == t(lang, Key::DialogOk)
            && text_of(dialog::control(ids::APPLY)) == t(lang, Key::DialogApply)
            && text_of(dialog::current()) == t(lang, Key::DialogTitle)
            && dialog::fonts_owned() == fonts_before + 1,
    );
    let running = t(lang, Key::StateRunning);
    ok &= step(
        "gui_list_keeps_the_settings_order_with_their_states",
        wait_until(
            &|| {
                list_count(list) == 2
                    && cell(list, 0, 0) == a.name
                    && cell(list, 1, 0) == b.name
                    && cell(list, 0, 1) == running
                    && cell(list, 1, 1) == t(lang, Key::StateHeld)
            },
            5,
        ),
    );
    ok &= step(
        "gui_first_instance_selected_and_the_list_focused",
        selected(list) == Some(0) && first_focus_on(list, &note) && visible(general(1, 1)),
    );
    ok &= step(
        "gui_saved_and_applied_settings_are_shown_apart",
        wait_until(
            &|| {
                text_of(general(1, 1)) == a.name
                    && text_of(general(1, 2)) == a.name
                    && text_of(general(2, 1)) == "R&D notes"
                    && text_of(general(2, 2)) == t(lang, Key::ValueNone)
                    && text_of(general(4, 1)) == new_port.to_string()
                    && text_of(general(4, 2)) == old_port.to_string()
                    && text_of(general(5, 1)) == a.id
                    && text_of(connect(1, 1)) == settings::endpoint(new_port)
                    && text_of(connect(1, 2)) == settings::endpoint(old_port)
            },
            5,
        ),
    );
    // The keyboard: Down selects B (by its id: its own values come), Tab and Shift+Tab move the
    // focus, the arrow on the tab control changes the page.
    ok &= step(
        "gui_keyboard_selects_the_next_instance",
        post(list, WM_KEYDOWN, VK_DOWN, 0)
            && wait_until(
                &|| {
                    selected(list) == Some(1)
                        && text_of(general(1, 1)) == b.name
                        && text_of(general(1, 2)) == t(lang, Key::ValueNotRunning)
                        && text_of(general(7, 1)) == t(lang, Key::StateHeld)
                        && text_of(general(9, 1)) == t(lang, Key::NoteTargetChanged)
                },
                5,
            ),
    );
    // Tab goes from the list into the page shown (its first field; the tab control holds the
    // pages, and Ctrl+Tab turns them), Shift+Tab (the previous control) back to the list.
    let forward = post(list, WM_KEYDOWN, VK_TAB, 0) && wait_until(&|| focus() == general(1, 1), 5);
    let back = post(dialog::current(), WM_NEXTDLGCTL, 1, 0) && wait_until(&|| focus() == list, 5);
    ok &= step("gui_tab_and_shift_tab_move_the_focus", forward && back);
    ok &= step(
        "gui_keyboard_switches_the_page_and_the_selection_stays",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(
                &|| {
                    page_of(tab) == 1
                        && visible(access(6, 1))
                        && !visible(general(1, 1))
                        && !text_of(access(6, 1)).is_empty()
                },
                5,
            )
            && selected(list) == Some(1),
    );
    // Logical modality: every tray operation is refused while it is shown.
    let refused = probes.refused.load(Ordering::SeqCst);
    wake.send(Msg::Act(Action::StartAll));
    wake.send(Msg::Act(Action::Reload));
    ok &= step(
        "gui_operations_refused_while_it_is_shown",
        wait_until(&|| probes.refused.load(Ordering::SeqCst) == refused + 2, 10) && dialog_open(),
    );
    // A's server crashes and is restarted while the dialog is shown: the list follows (the
    // selection, B, and the page stay). Then again with every update's notice lost: the watch
    // timer brings them.
    let crash = |lost: bool| {
        let Some(pid) = pid_of(&a.id) else {
            return false;
        };
        let before = dialog::updates();
        if lost {
            fault::arm(Fault::RefreshPostLost, fault::ALWAYS);
        }
        terminate(pid)
            && wait_until(&|| cell(list, 0, 1) != running, 10)
            && wait_until(
                &|| cell(list, 0, 1) == running && pid_of(&a.id).is_some_and(|now| now != pid),
                25,
            )
            && dialog::updates() > before
            && selected(list) == Some(1)
            && page_of(tab) == 1
    };
    ok &= step("gui_state_changes_reach_the_open_dialog", crash(false));
    ok &= step(
        "gui_lost_update_notices_are_made_up_for_by_the_watch_timer",
        crash(true) && fault::taken(Fault::RefreshPostLost) > 0,
    );
    fault::clear(Fault::RefreshPostLost);
    // Notices for another generation change nothing.
    std::thread::sleep(Duration::from_millis(700));
    let (before, current) = (dialog::updates(), dialog::current_generation().unwrap_or(0));
    let owner = probes.window.load(Ordering::SeqCst) as HWND;
    for other in [current.wrapping_sub(1), current + 1, 0] {
        post(owner, WM_DIALOG_REFRESH, other as WPARAM, 0);
    }
    std::thread::sleep(Duration::from_millis(700));
    ok &= step(
        "gui_notices_for_another_generation_change_nothing",
        dialog::updates() == before && dialog::current_generation() == generation,
    );
    // Resizing: the layout follows the edges; the window never gets smaller than its minimum.
    let dpi = dialog::laid_out_dpi();
    let large = resize(layout::scale(1400, dpi), layout::scale(900, dpi))
        && wait_until(&|| laid_out(dpi), 5);
    // Review round 1 (S2C4-05): the smallest window is the dialog's minimum, or the work area of
    // the monitor it is on when that is smaller (a 1280 x 400 one, say): measured here from that
    // monitor (as Windows reports it), the window's own frame (its window rectangle less its client
    // area, as it is now), and the minimum client area; Cancel stays whole inside the client area.
    // When a monitor's work area is smaller than the normal minimum (as this machine's 1280 x 400
    // one), the dialog's own window is moved there for this (the pointer, the monitors and their
    // scaling are left as they are), and back after.
    let mut home = RECT::default();
    // SAFETY: a query about the dialog's window.
    unsafe { GetWindowRect(dialog::current(), &mut home) };
    let frame_now = {
        let (window_w, window_h) = window_size();
        let (client_w, client_h) = client_size();
        (window_w - client_w, window_h - client_h)
    };
    let normal = layout::min_client(dpi);
    let small_area = smaller_work_area((normal.0 + frame_now.0, normal.1 + frame_now.1));
    if let Some(area) = small_area {
        move_dialog(area.left, area.top);
    }
    let small = resize(50, 50)
        && wait_until(
            &|| {
                let Some(work) = monitor_work_area() else {
                    return false;
                };
                let (w, h) = client_size();
                let (window_w, window_h) = window_size();
                let (frame_w, frame_h) = (window_w - w, window_h - h);
                let (min_w, min_h) = layout::min_client(dpi);
                let expected = ((min_w + frame_w).min(work.0), (min_h + frame_h).min(work.1));
                let close = client_rect_of(dialog::control(ids::CLOSE));
                let close_inside = close.left >= 0
                    && close.top >= 0
                    && close.right <= w
                    && close.bottom <= h
                    && close.right - close.left == layout::scale(layout::BUTTON_WIDTH, dpi);
                let normal_minimum_fits = min_w + frame_w <= work.0 && min_h + frame_h <= work.1;
                (window_w, window_h) == expected
                    && (!normal_minimum_fits || (w >= min_w && h >= min_h))
                    && close_inside
                    && laid_out(dpi)
            },
            5,
        );
    note(&format!(
        "minimum work_area={:?} window={:?} client={:?} dpi={dpi} on_smaller_monitor={}",
        monitor_work_area(),
        window_size(),
        client_size(),
        small_area.is_some()
    ));
    if small_area.is_some() {
        move_dialog(home.left, home.top);
        let _ = wait_until(&|| dialog::laid_out_dpi() == dpi, 5);
    }
    ok &= step(
        "gui_resize_lays_out_again_and_keeps_the_minimum",
        large && small && selected(list) == Some(1) && page_of(tab) == 1,
    );
    // At the minimum size, the notes are whole (the Host header one says what it is not).
    ok &= step(
        "gui_notes_are_whole_at_the_minimum_size",
        note_fits(access(5, 0)) && note_fits(connect(4, 0)) && note_fits(connect(8, 0)),
    );
    // UAT-11-B1: every note and every single row's read-only value of the three pages is whole
    // where it is (wrapped as its edit wraps it, as many lines high as it takes; the edit itself
    // tells), and every label and header title is shown in full (none is cut with an ellipsis:
    // they wrap).
    let wrapped = || {
        let mut all = vec![general(5, 1), general(7, 1), general(8, 1), general(9, 1)];
        all.extend([2, 5].map(|row| access(row, 0)));
        all.extend([4, 6, 7, 8, 9, 10, 11, 12, 13].map(|row| access(row, 1)));
        all.extend([2, 3, 4, 5, 6, 9].map(|row| connect(row, 1)));
        all.extend([8, 10, 11].map(|row| connect(row, 0)));
        // The labels and the header's titles (UAT-11-B1, B1-4: "Running approval generation").
        all.extend([1, 2, 3, 4, 5, 7, 8, 9].map(|row| general(row, 0)));
        all.extend([3, 4, 6, 7, 8, 9, 10, 11, 12, 13].map(|row| access(row, 0)));
        all.extend([1, 2, 3, 4, 5, 6, 9].map(|row| connect(row, 0)));
        for page in [general, access, connect] {
            all.extend([page(0, 1), page(0, 2)]);
        }
        all.into_iter().all(note_fits)
    };
    ok &= step("gui_wrapped_texts_are_whole_at_the_minimum_size", wrapped());
    let (scrolled, exercised) = page_scrolls_as_needed(access(0, 1), access(13, 1));
    note(&format!(
        "page_scroll dpi={dpi} exercised={exercised} scroll={:?} client={:?}",
        dialog::page_scroll(),
        client_size()
    ));
    ok &= step(
        "gui_page_scrolls_only_when_needed_at_the_minimum_size",
        scrolled,
    );
    let gdi_before_dpi = (dialog::gdi_objects(), dialog::fonts_owned());
    // UAT-11-B2: at 192 DPI (150 % and more) with the smallest window the work area allows, the
    // Access page scrolls when it is taller than its area: its last row is reached, the wheel
    // and the scroll bar move it; Tab onto a row out of view scrolls it into view; every wrapped
    // text stays whole.
    dpi_changed(dpi, 192);
    let high =
        wait_until(&|| laid_out(192), 5) && resize(50, 50) && wait_until(&|| laid_out(192), 5);
    let (scrolled, exercised) = page_scrolls_as_needed(access(0, 1), access(13, 1));
    note(&format!(
        "page_scroll dpi=192 exercised={exercised} scroll={:?} client={:?}",
        dialog::page_scroll(),
        client_size()
    ));
    ok &= step(
        "gui_high_dpi_page_scrolls_when_needed_and_reaches_its_last_row",
        high && scrolled && wrapped() && page_of(tab) == 1,
    );
    if exercised {
        // From the top, the focus on the row before the last (out of view), then Tab (a posted
        // key: the message loop's own path) to the last: scrolled into view.
        let focused = post(dialog::current(), WM_NEXTDLGCTL, access(12, 1) as WPARAM, 1)
            && wait_until(&|| focus() == access(12, 1), 5);
        let hidden_before = !in_page_area(access(13, 1));
        let moved = post(access(12, 1), WM_KEYDOWN, VK_TAB, 0)
            && wait_until(&|| focus() == access(13, 1), 5);
        let shown = wait_until(&|| in_page_area(access(13, 1)), 5);
        note(&format!(
            "tab_reveal focused={focused} hidden_before={hidden_before} moved={moved} \
             shown={shown} scroll={:?}",
            dialog::page_scroll()
        ));
        let revealed = focused
            && hidden_before
            && moved
            && shown
            && dialog::page_scroll().is_some_and(|(at, _, _)| at > 0);
        ok &= step(
            "gui_tab_onto_a_row_out_of_view_scrolls_it_into_view",
            revealed,
        );
        // Another page starts at its top.
        let turned = post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(
                &|| page_of(tab) == 2 && dialog::page_scroll().is_some_and(|(at, _, _)| at == 0),
                5,
            )
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 1, 5);
        ok &= step("gui_another_page_is_shown_from_its_top", turned);
        let _ = post(dialog::current(), WM_NEXTDLGCTL, list as WPARAM, 1);
    }
    dpi_changed(192, dpi);
    let _ = wait_until(&|| laid_out(dpi), 5);
    // DPI changes (as Windows sends them for another monitor), and back: the font, the layout and
    // the minimum follow; the window, its generation, selection and page stay; one font at a time,
    // and no GDI object is left behind.
    // Round and round: the first round may make what Windows keeps once per DPI (its themes'
    // parts); after it nothing may grow per change. The count is the whole process's (the tray
    // icon's own bitmaps come and go with the servers' states), so a slack of 2 is allowed: a
    // leak of one object per change would add 4 per round, 16 over the rounds measured.
    let gdi_after_prior_dpi = (dialog::gdi_objects(), dialog::fonts_owned());
    let mut each = true;
    let mut gdi = Vec::new();
    let mut first_settled = None;
    let dpi_repaints = dialog::dpi_repaints();
    for round in 0..5 {
        let mut from = dpi;
        for to in [144, 192, 120, dpi] {
            dpi_changed(from, to);
            each &= dialog::laid_out_dpi() == to
                && wait_until(&|| laid_out(to), 5)
                && dialog::fonts_owned() == fonts_before + 1
                && dialog::current_generation() == generation
                && selected(list) == Some(1)
                && page_of(tab) == 1
                && visible(access(6, 1));
            from = to;
        }
        gdi.push(dialog::gdi_objects());
        // UAT11-03: the first round's count once it settles back within the slack of the count
        // before it (as the open and close cycles below read theirs: what is still being freed
        // goes, a leak never does), or after 3 s; the count read at once is logged too.
        if round == 0 {
            wait_until(
                &|| dialog::gdi_objects() <= gdi_after_prior_dpi.0 + GDI_SLACK,
                3,
            );
            first_settled = Some(dialog::gdi_objects());
        }
    }
    note(&format!(
        "gdi_after_dpi_rounds={gdi:?} first_round_settled={first_settled:?}"
    ));
    ok &= step(
        "gui_dpi_changes_keep_the_window_selection_page_and_one_font",
        each,
    );
    // UAT-11-B3: each DPI change asks for the whole window, every control and its frame, to be
    // painted again (requests counted, never what the screen shows: the PO's test sees that).
    ok &= step(
        "gui_dpi_changes_ask_for_every_control_to_be_repainted",
        dialog::dpi_repaints() >= dpi_repaints + 20,
    );
    let (first_ok, later_ok) = dpi_gdi_checks(gdi_after_prior_dpi.0, first_settled, &gdi);
    ok &= step("gui_dpi_changes_leave_no_gdi_object", later_ok);
    ok &= step("gui_dpi_first_round_leaves_no_gdi_object", first_ok);
    // Enter applies nothing and closes nothing; Esc closes; Close closes a new one.
    let entered = post(list, WM_KEYDOWN, VK_RETURN, 0)
        && post(dialog::current(), WM_COMMAND, dialog::IDOK, 0);
    std::thread::sleep(Duration::from_millis(700));
    ok &= step("gui_enter_does_nothing", entered && dialog_open());
    ok &= step(
        "gui_escape_closes_and_frees_its_font",
        post(list, WM_KEYDOWN, VK_ESCAPE, 0)
            && wait_until(&dialog_gone, 10)
            && dialog::fonts_owned() == fonts_before,
    );
    std::thread::sleep(Duration::from_millis(1000));
    note(&format!(
        "gdi_sections before_open={gdi_before_open:?} before_dpi={gdi_before_dpi:?} \
         after_prior_dpi={gdi_after_prior_dpi:?} rounds={gdi:?} after_close={:?} \
         (gdi objects, fonts owned)",
        (dialog::gdi_objects(), dialog::fonts_owned())
    ));
    let reopened = open()
        && wait_until(&|| selected(dialog::control(ids::LIST)) == Some(0), 5)
        && dialog::current_generation() != generation;
    let close = dialog::control(ids::CLOSE);
    ok &= step(
        "gui_reopens_new_and_closes_with_its_close_button",
        reopened
            && post(
                dialog::current(),
                WM_COMMAND,
                dialog::IDCANCEL,
                close as LPARAM,
            )
            && wait_until(&dialog_gone, 10),
    );
    // A control that cannot be made: the window goes again, nothing is left, operations go on.
    fault::arm(Fault::ControlCreateFail, 1);
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let failed = wait_until(
        &|| fault::taken(Fault::ControlCreateFail) == 1 && dialog_gone(),
        10,
    );
    let (refused, before) = (probes.refused.load(Ordering::SeqCst), revision());
    wake.send(Msg::Act(Action::Reload));
    let accepted =
        wait_until(&|| revision() > before, 10) && probes.refused.load(Ordering::SeqCst) == refused;
    ok &= step(
        "gui_a_control_that_cannot_be_made_leaves_nothing",
        failed && accepted && dialog::fonts_owned() == fonts_before,
    );
    // No font can be made: the stock font is used, and never deleted.
    fault::arm(Fault::FontCreateFail, 1);
    let shown = open()
        && fault::taken(Fault::FontCreateFail) == 1
        && dialog::fonts_owned() == fonts_before
        && wait_until(&|| list_count(dialog::control(ids::LIST)) == 2, 5);
    let close = dialog::control(ids::CLOSE);
    ok &= step(
        "gui_stock_font_fallback_is_never_deleted",
        shown
            && post(
                dialog::current(),
                WM_COMMAND,
                dialog::IDCANCEL,
                close as LPARAM,
            )
            && wait_until(&dialog_gone, 10)
            && dialog::fonts_owned() == fonts_before,
    );
    // Opened and closed again and again: nothing grows (after the first, which may make what
    // Windows keeps once; the same slack as above: a leak per window adds 6 over these cycles).
    // A count read at once may still hold what is being freed (or the tray icon's bitmaps): each
    // is read once it settles back within the slack (a leak never settles), or after 3 s.
    let settled = |base: u32| {
        wait_until(&|| dialog::gdi_objects() <= base + GDI_SLACK, 3);
        dialog::gdi_objects()
    };
    std::thread::sleep(Duration::from_millis(1000));
    let base = dialog::gdi_objects();
    let mut cycles = vec![base];
    for _ in 0..7 {
        let cycled = open()
            && post(list_of_current(), WM_KEYDOWN, VK_ESCAPE, 0)
            && wait_until(&dialog_gone, 10);
        if !cycled {
            cycles.clear();
            break;
        }
        cycles.push(settled(base));
    }
    note(&format!("gdi_after_open_close={cycles:?}"));
    ok &= step(
        "gui_open_and_close_leave_no_gdi_object",
        cycles.len() == 8
            && cycles.iter().all(|count| *count <= base + GDI_SLACK)
            && dialog::fonts_owned() == fonts_before,
    );
    ok &= step(
        "gui_dialog_changes_no_file",
        file_before.is_some() && std::fs::read(settings::path(&app_dir)).ok() == file_before,
    );
    // The quit while it is shown: it goes with the tray, as ever.
    ok &= step("gui_shown_at_the_quit", open());
    wake.send(Msg::Quit);
    ok
}

/// A narrow real-window check of the Access controls with the isolated administration stub.
/// The quit variant leaves the first status request running and asks the tray to quit.
pub(super) fn run_admin(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
    quit_during_request: bool,
    unknown_grant: bool,
) -> bool {
    let mut step = stepper(log.clone());
    let lang = Lang::detect();
    let Some(saved) = settings::load(&app_dir)
        .ok()
        .and_then(|s| s.instances.first().cloned())
    else {
        step("admin_gui_saved_fixture", false);
        wake.send(Msg::Quit);
        return false;
    };
    if quit_during_request
        && !step(
            "admin_gui_both_servers_running",
            wait_until(
                &|| {
                    probes
                        .statuses
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|status| status.snapshot.state == ServerState::Running)
                        .count()
                        == 2
                },
                10,
            ),
        )
    {
        wake.send(Msg::Quit);
        return false;
    }
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| {
            probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN
                && !dialog::current().is_null()
        },
        10,
    );
    let mut ok = step("admin_gui_opens", opened);
    if !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    let approval = dialog::control(ids::page(1, 6, 1));
    let last = dialog::control(ids::page(1, 11, 1));
    let marker = app_dir.join(format!("stub-approved-{}", saved.id));
    let admin_record_path = std::env::var_os("MEMOCAMPUS_STUB_ADMIN_RECORD").map(PathBuf::from);
    let status_requests = || {
        admin_record_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| {
                text.lines()
                    .filter(|line| line.contains("\"op\":\"status\""))
                    .count()
            })
            .unwrap_or(0)
    };
    let cmd = |button: usize| {
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(1, 1, button) as usize,
            0,
        )
    };
    ok &= step(
        "admin_gui_access_tab",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1 && visible(approval), 5),
    );
    if quit_during_request {
        ok &= step(
            "admin_gui_request_running_at_quit",
            wait_until(
                &|| {
                    text_of(approval) == t(lang, Key::AdminChecking)
                        && admin_record_path.as_ref().is_some_and(|path| {
                            std::fs::read_to_string(path)
                                .is_ok_and(|text| text.contains("\"event\":\"start\""))
                        })
                },
                5,
            ),
        );
        let before =
            std::fs::read_to_string(std::env::var_os("MEMOCAMPUS_STUB_ADMIN_RECORD").unwrap())
                .unwrap_or_default();
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(1, 1, 1) as usize,
            0,
        );
        std::thread::sleep(Duration::from_millis(150));
        let after =
            std::fs::read_to_string(std::env::var_os("MEMOCAMPUS_STUB_ADMIN_RECORD").unwrap())
                .unwrap_or_default();
        let changes = |text: &str| {
            text.lines()
                .filter(|line| {
                    line.contains("\"op\":\"grant\"") || line.contains("\"op\":\"revoke\"")
                })
                .count()
        };
        ok &= step(
            "admin_gui_status_in_flight_rejects_change_command_without_overwriting_request",
            changes(&before) == changes(&after),
        );
        wake.send(Msg::SendWhileBusy(super::WM_ENDSESSION, 1, 0));
        return ok;
    }
    ok &= step(
        "admin_gui_status_none",
        wait_until(&|| text_of(approval) == t(lang, Key::AdminNone), 10),
    );
    let list = dialog::control(ids::LIST);
    ok &= step(
        "admin_gui_add_then_undo_keeps_saved_access_target",
        post(dialog::current(), WM_COMMAND, ids::ADD as usize, 0)
            && wait_until(&|| list_count(list) == 3 && selected(list) == Some(2), 5),
    );
    fault::arm(Fault::SelectionEventLost, 1);
    ok &= step(
        "admin_gui_discard_selection_notice_lost",
        post(dialog::current(), WM_COMMAND, ids::DISCARD as usize, 0)
            && wait_until(&|| list_count(list) == 2, 5)
            && fault::taken(Fault::SelectionEventLost) == 1,
    );
    post(tab, WM_KEYDOWN, VK_RIGHT, 0);
    ok &= step(
        "admin_gui_watch_recovers_saved_selection_and_access_status",
        wait_until(
            &|| {
                page_of(tab) == 1
                    && text_of(approval) == t(lang, Key::AdminNone)
                    && enabled(dialog::control(ids::page(1, 1, 1)))
            },
            10,
        ),
    );
    ok &= step(
        "admin_gui_selection_returns_to_original_saved_instance",
        post(list, WM_KEYDOWN, VK_UP, 0)
            && wait_until(
                &|| {
                    selected(list) == Some(0)
                        && text_of(approval) == t(lang, Key::AdminNone)
                        && enabled(dialog::control(ids::page(1, 1, 1)))
                },
                10,
            ),
    );
    ok &= step(
        "admin_gui_confirmation_precedes_grant",
        cmd(1)
            && wait_until(
                &|| text_of(dialog::control(ids::page(1, 2, 0))).contains(&saved.name),
                5,
            )
            && !marker.exists(),
    );
    let selected_before_lock = selected(list);
    // R2-05: the page key goes through the UI thread's own message loop (`page_key`), never a
    // call from this thread (whose `GUI` is empty: such a call does nothing).
    let turns_refused = dialog::page_probes().0;
    fault::arm(Fault::PageKeyCtrlHeld, 1);
    post(list, WM_KEYDOWN, VK_NEXT, 0);
    post(dialog::current(), WM_COMMAND, ids::ADD as usize, 0);
    post(dialog::current(), WM_COMMAND, ids::DISCARD as usize, 0);
    let page_refused = wait_until(&|| dialog::page_probes().0 > turns_refused, 5);
    std::thread::sleep(Duration::from_millis(100));
    ok &= step(
        "admin_gui_confirm_lock_guards_page_and_delayed_add_discard_handlers",
        page_refused
            && fault::taken(Fault::PageKeyCtrlHeld) >= 1
            && page_of(tab) == 1
            && selected(list) == selected_before_lock
            && list_count(list) == 2
            && text_of(dialog::control(ids::page(1, 2, 0))).contains(&saved.name),
    );
    let note = client_rect_of(dialog::control(ids::page(1, 2, 0)));
    let next = client_rect_of(dialog::control(ids::page(1, 3, 0)));
    ok &= step(
        "admin_gui_confirmation_note_does_not_overlap",
        note.bottom <= next.top,
    );
    if unknown_grant {
        ok &= step(
            "admin_gui_unknown_grant_and_current_status",
            cmd(0)
                && wait_until(
                    &|| {
                        std::fs::read_to_string(&marker).ok().as_deref() == Some("1")
                            && text_of(approval) == t(lang, Key::AdminThisTarget)
                            && text_of(last) == t(lang, Key::AdminResultUnknown)
                    },
                    10,
                ),
        );
        wake.send(Msg::Quit);
        return ok;
    }
    ok &= step(
        "admin_gui_grant_and_status",
        cmd(0)
            && wait_until(
                &|| {
                    marker.exists()
                        && text_of(approval) == t(lang, Key::AdminThisTarget)
                        && text_of(last) == t(lang, Key::AdminResultApproved)
                },
                10,
            ),
    );
    let connect_button = |part| {
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(2, 7, part) as usize,
            0,
        )
    };
    let token_field = || text_of(dialog::control(ids::page(2, 8, 0)));
    let hidden = || token_field() == t(lang, Key::BearerToken);
    let retrieved = || token_field() == "a".repeat(64);
    let copied = || text_of(dialog::control(ids::NOTICE)) == t(lang, Key::ConnectCopied);
    ok &= step(
        "connect_token_is_hidden_until_explicitly_requested",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 2 && hidden(), 5)
            && connect_button(1)
            && wait_until(&retrieved, 8)
            && connect_button(1)
            && wait_until(&hidden, 5),
    );
    ok &= step(
        "connect_token_can_be_copied_without_display",
        connect_button(2) && wait_until(&copied, 8) && hidden(),
    );
    let reads = || {
        admin_record_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or(0, |text| text.matches("\"op\":\"read_token\"").count())
    };
    fault::arm(Fault::ConnectCopyFailed, 1);
    let before_failed_copy = reads();
    ok &= step(
        "connect_token_copy_failure_is_reported",
        connect_button(2)
            && wait_until(
                &|| reads() > before_failed_copy && fault::taken(Fault::ConnectCopyFailed) == 1,
                8,
            )
            && wait_until(
                &|| text_of(dialog::control(ids::NOTICE)) == t(lang, Key::OpCopyFailed),
                5,
            )
            && !copied()
            && hidden(),
    );
    ok &= step(
        "connect_copy_failure_is_reported",
        connect_button(0)
            && wait_until(&copied, 5)
            && {
                fault::arm(Fault::ConnectCopyFailed, 1);
                connect_button(0)
            }
            && wait_until(
                &|| text_of(dialog::control(ids::NOTICE)) == t(lang, Key::OpCopyFailed),
                5,
            ),
    );
    let previous = reads();
    ok &= step(
        "connect_tab_departure_expires_a_pending_display",
        connect_button(1)
            && wait_until(&|| reads() > previous, 5)
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 1 && hidden(), 5),
    );
    std::thread::sleep(Duration::from_millis(600));
    ok &= step(
        "connect_late_result_does_not_return_on_reopening_the_tab",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 2 && hidden(), 5)
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 1, 5),
    );
    let rotation_marker = app_dir.join(format!("stub-regenerated-{}", saved.id));
    let rotation_button = dialog::control(ids::page(2, 7, 4));
    let running_pid = || {
        probes
            .statuses
            .lock()
            .unwrap()
            .iter()
            .find(|status| status.id == saved.id && status.snapshot.state == ServerState::Running)
            .and_then(|status| status.snapshot.pid)
    };
    let was_running = running_pid();
    ok &= step(
        "connect_regeneration_requires_a_visible_confirmation",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 2 && enabled(rotation_button), 5)
            && connect_button(1)
            && wait_until(&retrieved, 8)
            && {
                dialog::reserve_confirm_room(100_000);
                connect_button(4)
            }
            && wait_until(
                &|| text_of(dialog::control(ids::page(2, 10, 0))).contains(&saved.id),
                5,
            )
            && connect_button(4)
            && wait_until(
                &|| text_of(dialog::control(ids::NOTICE)) == t(lang, Key::AdminConfirmResize),
                5,
            )
            && !rotation_marker.exists()
            && retrieved(),
    );
    dialog::reserve_confirm_room(0);
    // UAT-06-B2: the Token's regeneration, confirmed and fitting: the tab control (its parent)
    // stays enabled and the button takes the mouse.
    ok &= step(
        "connect_regeneration_confirmation_button_takes_the_mouse",
        resize(1300, 870)
            && wait_until(&|| enabled(rotation_button), 5)
            && enabled(tab)
            && reachable(rotation_button),
    );
    // UAT11-02 / UAT11-04: the regeneration confirmed and fitting; its Execute, reached as a
    // command whatever the button's state, carries nothing out while the window does not show the
    // confirmation now (as on the Access page); shown again, it is enabled again.
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
        };
        let dialog_window = dialog::current();
        let note_window = dialog::control(ids::page(2, 10, 0));
        let click = || connect_button(4);
        let nothing = || !rotation_marker.exists() && text_of(note_window).contains(&saved.id);
        let shown_again = || {
            wait_until(
                &|| enabled(rotation_button) && text_of(note_window).contains(&saved.id),
                8,
            )
        };
        let own_font = font_of(note_window);
        let twin = twin_font(own_font);
        let relaid = || resize(1300, 869) && resize(1300, 870);
        let states: [(&str, bool); 5] = [
            (
                "hidden",
                refused_while(
                    &|| show_window(dialog_window, SW_HIDE),
                    &click,
                    &nothing,
                    &|| show_window(dialog_window, SW_SHOW),
                    &shown_again,
                ),
            ),
            (
                "minimized",
                refused_while(
                    &|| show_window(dialog_window, SW_MINIMIZE),
                    &click,
                    &nothing,
                    &|| show_window(dialog_window, SW_RESTORE),
                    &shown_again,
                ),
            ),
            (
                "another_page_shown",
                refused_while(
                    &|| select_tab_quietly(tab, 1),
                    &click,
                    &nothing,
                    &|| page_of(tab) == 2 || select_tab_quietly(tab, 2),
                    &shown_again,
                ),
            ),
            (
                "note_hidden",
                refused_while(
                    &|| show_window(note_window, SW_HIDE),
                    &click,
                    &nothing,
                    &|| show_window(note_window, SW_SHOW),
                    &shown_again,
                ),
            ),
            (
                // The same face and size (the same lines, the note still whole), but not the
                // dialog's font object: what was measured is not what is shown.
                "note_in_a_twin_font",
                twin != 0
                    && refused_while(
                        &|| set_font(note_window, twin),
                        &click,
                        &nothing,
                        &|| set_font(note_window, own_font) && relaid(),
                        &shown_again,
                    ),
            ),
        ];
        let twin_deleted = delete_font(twin);
        append_log(
            &log,
            &format!("selftest confirm_not_shown connect={states:?} twin_deleted={twin_deleted}"),
        );
        ok &= step(
            "connect_regeneration_not_shown_now_is_refused_and_shown_again_is_not",
            states.iter().all(|(_, held)| *held) && twin_deleted && !rotation_marker.exists(),
        );
    }
    ok &= step(
        "connect_regeneration_clears_old_token_and_restarts_only_after_success",
        resize(1300, 870)
            && wait_until(&|| enabled(rotation_button), 5)
            && connect_button(4)
            && wait_until(&|| rotation_marker.exists() && hidden(), 8)
            && wait_until(
                &|| {
                    was_running.is_some() && running_pid().is_some() && running_pid() != was_running
                },
                15,
            )
            && wait_until(
                &|| text_of(dialog::control(ids::NOTICE)) == t(lang, Key::RegenerateRestarted),
                5,
            )
            && connect_button(1)
            && wait_until(&|| token_field() == "b".repeat(64), 8)
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 1 && hidden(), 5),
    );
    ok &= step(
        "admin_gui_explicit_regrant",
        cmd(1)
            && wait_until(
                &|| {
                    text_of(dialog::control(ids::page(1, 2, 0)))
                        .contains(&t(lang, Key::AdminConfirmRegrant))
                },
                5,
            )
            && cmd(0)
            && wait_until(
                &|| std::fs::read_to_string(&marker).ok().as_deref() == Some("2"),
                10,
            ),
    );
    ok &= step(
        "admin_gui_regrant_status_reconfirmed_before_revoke",
        wait_until(&|| status_requests() >= 5, 10)
            && wait_until(&|| text_of(approval) == t(lang, Key::AdminThisTarget), 10),
    );
    let confirm_withdrawal = || {
        let note = dialog::control(ids::page(1, 2, 0));
        let expected = fill(
            lang,
            Key::AdminConfirmRevoke,
            &[("name", &saved.name), ("target", &saved.vault_path)],
        );
        cmd(2)
            && wait_until(&|| text_of(note) == expected && note_fits(note), 5)
            && cmd(0)
            && wait_until(
                &|| {
                    !marker.exists()
                        && text_of(approval) == t(lang, Key::AdminNone)
                        && text_of(last) == t(lang, Key::AdminResultRevoked)
                },
                10,
            )
    };
    ok &= step("admin_gui_revoke_without_stopping", confirm_withdrawal());
    ok &= step(
        "admin_gui_revoke_other_target_for_the_same_instance",
        std::fs::write(&marker, "other-target").is_ok()
            && cmd(0)
            && wait_until(&|| text_of(approval) == t(lang, Key::AdminOtherTarget), 10)
            && confirm_withdrawal(),
    );
    wake.send(Msg::Quit);
    ok
}

/// `--selftest-scenario gui-admin-guards` (review round 2): the Access tab's guards, each through
/// the product's own handlers on the UI thread (messages posted to the dialog's windows, or sent
/// to them; never a dialog function called from this thread):
/// - R2-06: an instance the manager still lists after it left the saved settings is never
///   confirmed for or asked about;
/// - R2-05: page keys (Ctrl+Tab, Ctrl+PageDown, Ctrl+PageUp through the message loop's
///   `page_key`), the tab control's page change and the list's selection work normally, are
///   refused while a confirmation is shown, and work again after it;
/// - R2-01: a confirmation that does not fit (the window one pixel too small for it) cannot be
///   carried out by a click that reaches the handler, grant or revoke; nor one measured for an
///   earlier size, nor an unmeasured one; it can once it fits, and Back and Cancel leave it;
/// - R2-04: an older generation's late `EVENT_ADMIN` never drops the newer dialog's request: it
///   is sent once, a duplicate event sends nothing more, and the dialog's lock ends;
/// - the Access actions are disabled, and refused when clicked, while a save's result is not
///   known (`SaveUnknown`) and while the settings file cannot be used (`Writable::Unusable`).
pub(super) fn run_admin_guards(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
) -> bool {
    let mut step = stepper(log.clone());
    let lang = Lang::detect();
    let on_disk = settings::load(&app_dir).ok();
    let Some((a, b)) = on_disk
        .as_ref()
        .filter(|s| s.instances.len() >= 2)
        .map(|s| (s.instances[0].clone(), s.instances[1].clone()))
    else {
        step("admin_guards_fixture", false);
        wake.send(Msg::Quit);
        return false;
    };
    let statuses = || probes.statuses.lock().unwrap().clone();
    let status_of = |id: &str| statuses().into_iter().find(|s| s.id == id);
    let revision = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.revision)
    };
    let record_path = std::env::var_os("MEMOCAMPUS_STUB_ADMIN_RECORD").map(PathBuf::from);
    let requests = |op: &str, id: &str| {
        record_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| {
                text.lines()
                    .filter(|line| {
                        (op.is_empty() || line.contains(&format!("\"op\":\"{op}\"")))
                            && line.contains(id)
                    })
                    .count()
            })
            .unwrap_or(0)
    };
    let changes = || requests("grant", "") + requests("revoke", "");
    // R2-06's fixture, before the dialog (operations are refused while it is shown): B leaves the
    // saved settings while it runs; the manager still lists it (held as removed).
    let mut without_b = on_disk.clone().unwrap();
    without_b.instances.retain(|instance| instance.id != b.id);
    let before = revision();
    let removed = settings::save(&app_dir, &without_b).is_ok() && {
        wake.send(Msg::Act(Action::Reload));
        wait_until(&|| revision() > before, 10)
            && wait_until(
                &|| status_of(&b.id).is_some_and(|s| s.hold == Some(Hold::Removed)),
                15,
            )
    };
    let mut ok = step(
        "admin_guards_b_left_the_settings_and_is_still_listed",
        removed,
    );
    let open = |probes: &Probes| {
        wake.send(Msg::Act(Action::OpenSettingsDialog));
        wait_until(
            &|| {
                probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN
                    && !dialog::current().is_null()
            },
            10,
        )
    };
    let opened = open(&probes);
    ok &= step("admin_guards_dialog_opens", opened);
    if !removed || !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    let list = dialog::control(ids::LIST);
    let execute = || dialog::control(ids::page(1, 1, 0));
    let grant_button = || dialog::control(ids::page(1, 1, 1));
    let revoke_button = || dialog::control(ids::page(1, 1, 2));
    let note = || text_of(dialog::control(ids::page(1, 2, 0)));
    let approval = || text_of(dialog::control(ids::page(1, 6, 1)));
    let notice = || text_of(dialog::control(ids::NOTICE));
    let cmd = |button: usize| {
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(1, 1, button) as usize,
            0,
        )
    };
    let settle = || std::thread::sleep(Duration::from_millis(300));
    // A page key as the UI thread's message loop gets it: the key posted to the list, Ctrl taken
    // as held for it (a posted key carries no keyboard state).
    let page_key = |key: usize| {
        fault::arm(Fault::PageKeyCtrlHeld, 1);
        post(dialog::control(ids::LIST), WM_KEYDOWN, key, 0)
    };
    // The tab control's own page change, as a click on a tab makes it: its selection moved, then
    // its notification sent to the dialog (handled on the UI thread; this thread waits for it).
    let tab_click = |page: usize| {
        use windows_sys::Win32::UI::Controls::{NMHDR, TCM_SETCURSEL, TCN_SELCHANGE};
        let header = NMHDR {
            hwndFrom: dialog::control(ids::TAB),
            idFrom: ids::TAB as usize,
            code: TCN_SELCHANGE,
        };
        // SAFETY: messages to the dialog's own windows; the header lives for the sent call.
        unsafe {
            SendMessageW(dialog::control(ids::TAB), TCM_SETCURSEL, page, 0);
            SendMessageW(
                dialog::current(),
                windows_sys::Win32::UI::WindowsAndMessaging::WM_NOTIFY,
                ids::TAB as usize,
                &header as *const NMHDR as LPARAM,
            );
        }
    };

    // R2-05, normal state: each way of turning the page really turns it (no no-op passes).
    let done = || dialog::page_probes().2;
    let start = done();
    ok &= step(
        "admin_guards_pages_turn_normally_on_the_ui_thread",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1 && done() > start, 5)
            && page_key(VK_NEXT)
            && wait_until(&|| page_of(tab) == 2, 5)
            && page_key(VK_PRIOR)
            && wait_until(&|| page_of(tab) == 1, 5)
            && page_key(VK_TAB)
            && wait_until(&|| page_of(tab) == 2, 5)
            && {
                tab_click(1);
                page_of(tab) == 1
            }
            && fault::taken(Fault::PageKeyCtrlHeld) == 3
            && done() >= start + 5,
    );
    ok &= step(
        "admin_guards_status_of_a",
        wait_until(&|| selected(list) == Some(0), 5)
            && wait_until(&|| approval() == t(lang, Key::AdminNone), 10)
            && enabled(execute()),
    );

    // R2-06: B is listed (the manager still has it), not saved: its Access actions are disabled,
    // and a click that reaches the handler confirms nothing and asks nothing.
    let help = t(lang, Key::AdminHelp);
    ok &= step(
        "admin_guards_removed_b_selected_actions_disabled",
        post(list, WM_KEYDOWN, VK_DOWN, 0)
            && wait_until(&|| selected(list) == Some(1), 5)
            && wait_until(
                &|| !enabled(execute()) && !enabled(grant_button()) && !enabled(revoke_button()),
                5,
            ),
    );
    let b_before = requests("", &b.id);
    // One at a time (an earlier one's lock must not be what refuses a later one): no
    // confirmation, no request handed to the UI (whose refusal is logged as `admin_not_sent`).
    let not_sent = || {
        log.as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or(0, |text| text.matches("admin_not_sent").count())
    };
    let not_sent_before = not_sent();
    let mut each_refused = true;
    for button in [2, 1, 0] {
        cmd(button);
        settle();
        each_refused &= note() == help && !note().contains(&b.name) && enabled(list);
    }
    ok &= step(
        "admin_guards_removed_b_direct_commands_confirm_and_send_nothing",
        each_refused
            && not_sent() == not_sent_before
            && requests("", &b.id) == b_before
            && enabled(list)
            && page_key(VK_NEXT)
            && wait_until(&|| page_of(tab) == 2, 5)
            && page_key(VK_PRIOR)
            && wait_until(&|| page_of(tab) == 1, 5),
    );
    ok &= step(
        "admin_guards_back_to_a",
        post(list, WM_KEYDOWN, VK_UP, 0)
            && wait_until(&|| selected(list) == Some(0), 5)
            && wait_until(
                &|| approval() == t(lang, Key::AdminNone) && enabled(execute()),
                10,
            ),
    );

    // R2-05, locked: while the grant is confirmed every page turn and selection change is
    // refused (counted where the handlers refuse it) and the page and selection stay.
    ok &= step(
        "admin_guards_grant_confirmation_shown",
        cmd(1) && wait_until(&|| note().contains(&a.name), 5) && enabled(execute()),
    );
    // UAT-06-B2: confirming, the tab control (the buttons' parent) stays enabled, and Execute and
    // Back (enabled by their own conditions) are found by the hit test at their middle.
    ok &= step(
        "admin_guards_grant_confirmation_buttons_take_the_mouse",
        enabled(tab)
            && enabled(execute())
            && enabled(grant_button())
            && reachable(execute())
            && reachable(grant_button()),
    );
    let (turns, changes_refused, _) = dialog::page_probes();
    // Armed once for the three keys (arming again before the UI thread takes one would not add).
    fault::arm(Fault::PageKeyCtrlHeld, 3);
    for key in [VK_TAB, VK_NEXT, VK_PRIOR] {
        post(list, WM_KEYDOWN, key, 0);
    }
    post(tab, WM_KEYDOWN, VK_RIGHT, 0);
    post(list, WM_KEYDOWN, VK_DOWN, 0);
    let refused = wait_until(&|| dialog::page_probes().0 >= turns + 3, 5);
    tab_click(2);
    settle();
    append_log(
        &log,
        &format!(
            "selftest note=page_lock probes={:?} before=({turns},{changes_refused}) page={} selected={:?}",
            dialog::page_probes(),
            page_of(tab),
            selected(list)
        ),
    );
    ok &= step(
        "admin_guards_confirmation_locks_page_keys_tab_and_selection",
        refused
            && dialog::page_probes().1 > changes_refused
            && page_of(tab) == 1
            && selected(list) == Some(0)
            && note().contains(&a.name),
    );
    // UAT-06-B2: a click on a tab (the tab control's own mouse handling) is refused before the
    // selection moves (`TCN_SELCHANGING`); the page shown, the selection and the lock stay.
    let refused_before = dialog::page_probes().1;
    ok &= step(
        "admin_guards_confirmation_refuses_a_click_on_a_tab",
        click_tab(2)
            && wait_until(&|| dialog::page_probes().1 > refused_before, 5)
            && page_of(tab) == 1
            && visible(execute())
            && !visible(dialog::control(ids::page(2, 7, 4)))
            && selected(list) == Some(0)
            && !enabled(list)
            && enabled(tab)
            && note().contains(&a.name),
    );

    // R2-01: the confirmation does not fit (the self-test reserves exactly the room it has, then
    // the window is made one pixel smaller): disabled, and a click that reaches the handler asks
    // for nothing; once it fits again it can be carried out; one pixel smaller again, it cannot.
    let (w, h) = window_size();
    let room = dialog::confirm_room();
    dialog::reserve_confirm_room(room);
    let resize_hint = t(lang, Key::AdminConfirmResize);
    // One pixel smaller than the size it fits at (`resize` is refused below the window's minimum:
    // the client height is checked to have really changed).
    let unfit = |label: &str, step: &mut dyn FnMut(&str, bool) -> bool| {
        let grants = changes();
        let before_h = client_size().1;
        let resized = resize(w, h - 1) && wait_until(&|| client_size().1 == before_h - 1, 5);
        let disabled = wait_until(&|| !enabled(execute()) && notice() == resize_hint, 5);
        cmd(0);
        settle();
        step(
            label,
            resized
                && disabled
                && changes() == grants
                && !enabled(execute())
                && note().contains(&a.name),
        )
    };
    ok &= unfit("admin_guards_grant_unfit_click_refused", &mut step);
    ok &= step(
        "admin_guards_grant_fits_after_resize",
        resize(w, h)
            && wait_until(
                &|| enabled(execute()) && notice() != resize_hint && note().contains(&a.name),
                5,
            ),
    );
    // Measured for this size, then the room shrinks with no new layout: the click measures again
    // and asks for nothing.
    dialog::reserve_confirm_room(room + 1);
    let grants = changes();
    cmd(0);
    settle();
    ok &= step(
        "admin_guards_stale_fit_is_measured_again_at_the_click",
        changes() == grants && !enabled(execute()) && note().contains(&a.name),
    );
    dialog::reserve_confirm_room(room);
    ok &= step(
        "admin_guards_grant_fits_again",
        resize(w, h - 1) && resize(w, h) && wait_until(&|| enabled(execute()), 5),
    );
    ok &= unfit("admin_guards_grant_unfit_again_click_refused", &mut step);
    ok &= step(
        "admin_guards_back_leaves_the_unfit_confirmation",
        enabled(grant_button())
            && cmd(1)
            && wait_until(
                &|| note() == help && enabled(list) && enabled(revoke_button()),
                5,
            )
            && changes() == 0,
    );
    // Revoke with no room: unmeasured as it starts, then measured unfit.
    dialog::reserve_confirm_room(100_000);
    ok &= step(
        "admin_guards_revoke_confirmation_unfit_from_its_start",
        cmd(2)
            // The full saved path is shown even when the outer viewport cannot fit the note.
            && wait_until(&|| note().contains(&a.name) && note().contains(&a.vault_path), 5)
            && wait_until(&|| !enabled(execute()) && notice() == resize_hint, 5),
    );
    // UAT-06-B2: Execute is refused (it does not fit), Back takes the mouse; the tab stays enabled.
    ok &= step(
        "admin_guards_revoke_confirmation_back_takes_the_mouse",
        enabled(tab) && !enabled(execute()) && reachable(grant_button()),
    );
    cmd(0);
    settle();
    ok &= step(
        "admin_guards_revoke_unfit_click_refused_and_cancel_leaves_it",
        changes() == 0
            && post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
            && wait_until(&|| note() == help && enabled(list), 5)
            && probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN,
    );
    dialog::reserve_confirm_room(0);
    resize(w, h);
    // A note that cannot be measured (no DC, no width): never carried out.
    fault::arm(Fault::ConfirmNoteUnmeasured, fault::ALWAYS);
    ok &= step(
        "admin_guards_unmeasured_confirmation_refused",
        cmd(1)
            && wait_until(&|| note().contains(&a.name), 5)
            && wait_until(&|| !enabled(execute()), 5)
            && cmd(0)
            && {
                settle();
                changes() == 0 && fault::taken(Fault::ConfirmNoteUnmeasured) > 0
            },
    );
    fault::clear(Fault::ConfirmNoteUnmeasured);
    ok &= step(
        "admin_guards_measured_again_it_fits_then_back",
        resize(w, h - 1)
            && resize(w, h)
            && wait_until(&|| enabled(execute()), 5)
            && cmd(1)
            && wait_until(&|| note() == help, 5)
            && changes() == 0,
    );
    // UAT-11-B2 (B2-2): at 192 DPI (150 % and more) with the smallest window the work area
    // allows, the page may be taller than its area: the confirmation still fits when its action
    // row and whole note can be shown at once, starts scrolled to show them, and Execute is
    // enabled. Scrolled away (the page's end) so that they are not all shown, a click asks for
    // nothing, says to scroll, and scrolls them back into view; Back leaves it.
    let dpi = dialog::laid_out_dpi();
    let home = window_size();
    dpi_changed(dpi, 192);
    let high = wait_until(&|| dialog::laid_out_dpi() == 192, 5) && resize(50, 50);
    settle();
    let scroll_hint = t(lang, Key::AdminConfirmScroll);
    let note_control = || dialog::control(ids::page(1, 2, 0));
    let shown_at_once =
        || in_page_area(execute()) && in_page_area(grant_button()) && in_page_area(note_control());
    let confirmed_high = high
        && cmd(1)
        && wait_until(
            &|| {
                note().contains(&a.name)
                    && enabled(execute())
                    && reachable(execute())
                    && reachable(grant_button())
                    && shown_at_once()
                    && dialog::shows_whole(note_control())
            },
            5,
        );
    let scrollable = dialog::page_scroll().is_some_and(|(_, view, content)| content > view);
    append_log(
        &log,
        &format!(
            "selftest admin_confirmation dpi=192 scroll={:?} client={:?} scrollable={scrollable}",
            dialog::page_scroll(),
            client_size()
        ),
    );
    ok &= step(
        "admin_guards_high_dpi_confirmation_fits_shown_at_once_and_execute_enabled",
        confirmed_high && changes() == 0,
    );
    if scrollable {
        use windows_sys::Win32::UI::WindowsAndMessaging::SB_BOTTOM;
        let grants = changes();
        let away = page_scroll_request(SB_BOTTOM as u32) && wait_until(&|| !shown_at_once(), 5);
        if away {
            cmd(0);
            settle();
            ok &= step(
                "admin_guards_scrolled_away_click_refused_and_scrolled_back",
                changes() == grants
                    && wait_until(
                        &|| notice() == scroll_hint && shown_at_once() && enabled(execute()),
                        5,
                    )
                    && note().contains(&a.name),
            );
        } else {
            append_log(
                &log,
                "selftest admin_confirmation the page end still shows the whole confirmation",
            );
        }
    }
    ok &= step(
        "admin_guards_high_dpi_back_leaves_the_confirmation",
        enabled(grant_button())
            && cmd(1)
            && wait_until(&|| note() == help && enabled(list), 5)
            && changes() == 0,
    );
    dpi_changed(192, dpi);
    let _ = wait_until(&|| dialog::laid_out_dpi() == dpi, 5);
    resize(home.0, home.1);
    let _ = wait_until(&|| window_size() == home, 5);
    // R2-05: after the confirmation the pages turn again.
    ok &= step(
        "admin_guards_pages_turn_again_after_the_confirmation",
        page_key(VK_NEXT) && wait_until(&|| page_of(tab) == 2, 5) && {
            tab_click(1);
            page_of(tab) == 1
        },
    );
    // UAT-06-B2: and a click on a tab turns it again (the same handling that refused it above).
    let done_before = dialog::page_probes().2;
    ok &= step(
        "admin_guards_a_click_on_a_tab_turns_the_page_after_the_confirmation",
        click_tab(2)
            && wait_until(
                &|| page_of(tab) == 2 && dialog::page_probes().2 > done_before,
                5,
            )
            && click_tab(1)
            && wait_until(&|| page_of(tab) == 1 && visible(execute()), 5),
    );
    // UAT-06-B2 (drawing): a confirmation shown and left each ask for the tab control to be
    // painted again (requests counted, never what the screen shows: the PO's test sees that); a
    // resize (the tab control itself moves) asks for none. Back is "戻る(&B)" / "&Back", the one
    // shown control with the mnemonic B (a posted Alt+B carries no keyboard state: the key itself
    // is the PO's test); its command leaves the confirmation.
    let repaints = dialog::page_repaints();
    let frames = dialog::list_frame_repaints();
    ok &= step(
        "admin_guards_confirmation_asks_for_a_repaint_and_back_reads_back",
        cmd(1)
            && wait_until(
                &|| {
                    note().contains(&a.name)
                        && enabled(execute())
                        && dialog::page_repaints() > repaints
                },
                5,
            )
            && enabled(tab)
            && text_of(execute()) == t(lang, Key::AdminConfirm)
            && text_of(grant_button()) == t(lang, Key::AdminBack)
            && t(lang, Key::AdminBack).contains("(&B)") == (lang == Lang::Ja)
            && t(lang, Key::AdminBack).contains("&B")
            && shown_with_mnemonic('b') == vec![grant_button()],
    );
    // UAT-11-B3: the list, disabled while the confirmation is shown, has its frame (the border
    // drawn for its state) asked to be painted again (a request counted).
    ok &= step(
        "admin_guards_confirmation_asks_for_the_disabled_list_frame_to_be_repainted",
        !enabled(list) && dialog::list_frame_repaints() > frames,
    );
    let shown = dialog::page_repaints();
    let frames_shown = dialog::list_frame_repaints();
    let before_h = client_size().1;
    let resized = resize(w, h - 1)
        && wait_until(&|| client_size().1 == before_h - 1, 5)
        && resize(w, h)
        && wait_until(&|| client_size().1 == before_h && enabled(execute()), 5);
    ok &= step(
        "admin_guards_a_resize_asks_for_no_page_repaint",
        resized && dialog::page_repaints() == shown && note().contains(&a.name),
    );
    ok &= step(
        "admin_guards_back_leaves_the_confirmation_and_asks_for_a_repaint",
        cmd(1)
            && wait_until(
                &|| note() == help && enabled(list) && dialog::page_repaints() > shown,
                5,
            )
            && changes() == 0
            && page_of(tab) == 1,
    );
    // UAT-11-B3: and enabled again, its frame too.
    ok &= step(
        "admin_guards_back_asks_for_the_enabled_list_frame_to_be_repainted",
        enabled(list) && dialog::list_frame_repaints() > frames_shown,
    );

    // R2-04: a new generation; its grant's EVENT_ADMIN follows a late one of generation 1.
    ok &= step(
        "admin_guards_dialog_reopened",
        post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
            && wait_until(
                &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
                8,
            )
            && open(&probes),
    );
    let generation = dialog::current_generation().unwrap_or(0);
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "admin_guards_generation_2_grant_confirmed",
        generation >= 2
            && post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1, 5)
            && wait_until(
                &|| approval() == t(lang, Key::AdminNone) && enabled(execute()),
                10,
            )
            && cmd(1)
            && wait_until(&|| note().contains(&a.name), 5)
            && wait_until(&|| enabled(execute()), 5),
    );
    let owner = probes.window.load(Ordering::SeqCst) as HWND;
    let late_event = |generation: u64| {
        // SAFETY: a posted message to the tray's own window; nothing waits.
        unsafe {
            PostMessageW(
                owner,
                dialog::WM_DIALOG_EVENT,
                generation as WPARAM,
                dialog::EVENT_ADMIN,
            ) != 0
        }
    };
    // UAT11-02 / UAT11-04: generation 2's grant is confirmed and fits; Execute, reached as a
    // command whatever the button's state, carries nothing out while the window does not show the
    // confirmation now: the dialog hidden, minimized, its tab control showing another page, the
    // note hidden, the note in another font than the dialog's (measured again: unmeasured). Shown
    // again, Execute is enabled again (and carried out below).
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
        };
        let dialog_window = dialog::current();
        let note_window = dialog::control(ids::page(1, 2, 0));
        let grants = requests("grant", &a.id);
        let click = || cmd(0);
        let nothing = || requests("grant", &a.id) == grants && note().contains(&a.name);
        let shown_again = || wait_until(&|| enabled(execute()) && note().contains(&a.name), 8);
        let own_font = font_of(note_window);
        let twin = twin_font(own_font);
        // A layout measures the note again (in the dialog's font, put back).
        let relaid = || resize(w, h - 1) && resize(w, h);
        let states: [(&str, bool); 5] = [
            (
                "hidden",
                refused_while(
                    &|| show_window(dialog_window, SW_HIDE),
                    &click,
                    &nothing,
                    &|| show_window(dialog_window, SW_SHOW),
                    &shown_again,
                ),
            ),
            (
                "minimized",
                refused_while(
                    &|| show_window(dialog_window, SW_MINIMIZE),
                    &click,
                    &nothing,
                    &|| show_window(dialog_window, SW_RESTORE),
                    &shown_again,
                ),
            ),
            (
                "another_page_shown",
                refused_while(
                    &|| select_tab_quietly(tab, 2),
                    &click,
                    &nothing,
                    &|| page_of(tab) == 1 || select_tab_quietly(tab, 1),
                    &shown_again,
                ),
            ),
            (
                "note_hidden",
                refused_while(
                    &|| show_window(note_window, SW_HIDE),
                    &click,
                    &nothing,
                    &|| show_window(note_window, SW_SHOW),
                    &shown_again,
                ),
            ),
            (
                // The same face and size (the same lines, the note still whole), but not the
                // dialog's font object: what was measured is not what is shown.
                "note_in_a_twin_font",
                twin != 0
                    && refused_while(
                        &|| set_font(note_window, twin),
                        &click,
                        &nothing,
                        &|| set_font(note_window, own_font) && relaid(),
                        &shown_again,
                    ),
            ),
        ];
        let twin_deleted = delete_font(twin);
        append_log(
            &log,
            &format!("selftest confirm_not_shown access={states:?} twin_deleted={twin_deleted}"),
        );
        ok &= step(
            "admin_guards_confirmation_not_shown_now_is_refused_and_shown_again_is_not",
            states.iter().all(|(_, held)| *held)
                && twin_deleted
                && enabled(execute())
                && requests("grant", &a.id) == grants,
        );
    }
    // Same thread, same queue: the click is handled first (it puts generation 2's request and
    // posts its event), then generation 1's late event, then generation 2's.
    ok &= step(
        "admin_guards_older_generation_event_keeps_the_newer_request",
        cmd(0)
            && late_event(generation - 1)
            && wait_until(&|| requests("grant", &a.id) == 1, 10)
            && wait_until(&|| approval() == t(lang, Key::AdminThisTarget), 10),
    );
    late_event(generation);
    late_event(generation - 1);
    settle();
    ok &= step(
        "admin_guards_duplicate_events_send_nothing_more_and_the_lock_ends",
        requests("grant", &a.id) == 1
            && enabled(dialog::control(ids::LIST))
            && enabled(execute())
            && enabled(revoke_button())
            && page_key(VK_NEXT)
            && wait_until(&|| page_of(tab) == 2, 5)
            && page_key(VK_PRIOR)
            && wait_until(&|| page_of(tab) == 1, 5),
    );

    // Save result not known: the Access actions are disabled and refused.
    let description = dialog::control(ids::page(
        0,
        crate::dialog_model::field_row(crate::draft::Field::Description),
        1,
    ));
    fault::arm(Fault::SaveUnknown, 1);
    let value: Vec<u16> = "save unknown".encode_utf16().chain([0]).collect();
    ok &= step(
        "admin_guards_save_unknown",
        !description.is_null()
            // SAFETY: a message to the dialog's own edit; the text lives for the call.
            && unsafe { SendMessageW(description, WM_SETTEXT, 0, value.as_ptr() as LPARAM) } != 0
            && post(dialog::current(), WM_COMMAND, ids::APPLY as usize, 0)
            && wait_until(&|| notice() == t(lang, Key::NoticeSaveUnknown), 15)
            && wait_until(
                &|| !enabled(execute()) && !enabled(grant_button()) && !enabled(revoke_button()),
                5,
            ),
    );
    let all_before = requests("", "");
    for button in [0, 1, 2] {
        cmd(button);
    }
    settle();
    ok &= step(
        "admin_guards_save_unknown_direct_commands_refused",
        requests("", "") == all_before && note() == help,
    );
    // The settings file cannot be used (`Writable::Unusable`): reopened, the same.
    // Cancel, and once more when the first only warned of the unsaved change.
    let closed = post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
        && {
            settle();
            if probes.dialog_phase.load(Ordering::SeqCst) != DIALOG_CLOSED {
                post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0);
            }
            true
        }
        && wait_until(
            &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
            8,
        );
    let before = revision();
    let unusable = closed
        && std::fs::write(settings::path(&app_dir), b"{ not settings").is_ok()
        && {
            wake.send(Msg::Act(Action::Reload));
            wait_until(&|| revision() > before, 10)
        }
        && wait_until(
            &|| {
                probes
                    .controller
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|c| c.settings_invalid.is_some())
            },
            10,
        )
        && open(&probes);
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "admin_guards_unusable_file_actions_disabled",
        unusable
            && post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1, 5)
            && wait_until(
                &|| !enabled(execute()) && !enabled(grant_button()) && !enabled(revoke_button()),
                5,
            ),
    );
    let all_before = requests("", "");
    for button in [0, 1, 2] {
        cmd(button);
    }
    settle();
    ok &= step(
        "admin_guards_unusable_direct_commands_refused",
        requests("", "") == all_before && note() == help,
    );
    wake.send(Msg::Quit);
    ok
}

pub(super) fn run_delete(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
    session_end: bool,
) -> bool {
    use crate::controller::DeleteOutcome;
    use crate::settings::SaveOutcome;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME};

    let mut step = stepper(log);
    let lang = Lang::detect();
    let settings = || settings::load(&app_dir).unwrap();
    let before = settings();
    let [a, b] = before.instances.as_slice() else {
        wake.send(Msg::Quit);
        return step("delete_fixture", false);
    };
    let outcomes = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|state| state.deletion.clone())
    };
    let orphan_outcome = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|state| {
                state
                    .orphan_recovery
                    .as_ref()
                    .map(|report| report.outcome.clone())
            })
    };
    let command = |id| {
        let window = dialog::current();
        if window.is_null() {
            return false;
        }
        // SAFETY: this is our own dialog. Wait for the handler before changing a fit fault
        // or asserting that a forged command was refused.
        unsafe { SendMessageW(window, WM_COMMAND, id, 0) };
        true
    };
    let delete = || command(ids::page(1, 1, 4) as usize);
    let execute = || command(ids::page(1, 1, 0) as usize);
    let delete_button = || dialog::control(ids::page(1, 1, 4));
    let note = || text_of(dialog::control(ids::page(1, 2, 0)));
    let notice = || text_of(dialog::control(ids::NOTICE));
    let intent = || {
        crate::deletions::read(&app_dir)
            .unwrap()
            .unwrap_or_default()
    };
    let list = || dialog::control(ids::LIST);
    let wait_delete = || wait_until(&|| enabled(delete_button()), 10);
    let access = || {
        post(dialog::control(ids::TAB), WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(dialog::control(ids::TAB)) == 1, 5)
    };
    let wait_running =
        wait_until(
            &|| {
                probes.statuses.lock().unwrap().iter().any(|status| {
                    status.id == a.id && status.snapshot.state == ServerState::Running
                })
            },
            10,
        );
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| {
            probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN
                && !dialog::current().is_null()
        },
        10,
    ) && access()
        && wait_delete();
    if !step(
        "delete_running_fixture_and_access_tab",
        wait_running && opened,
    ) {
        wake.send(Msg::Quit);
        return false;
    }
    let mut ok = true;
    if session_end {
        let both_running = wait_until(
            &|| {
                probes
                    .statuses
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|status| status.snapshot.state == ServerState::Running)
                    .count()
                    == 2
            },
            10,
        );
        fault::hold(Fault::SaveSlow);
        fault::arm(Fault::SaveSlow, 1);
        let started = step(
            "delete_session_end_after_forget_before_save",
            both_running
                && resize(1300, 870)
                && delete()
                && wait_until(&|| enabled(dialog::control(ids::page(1, 1, 0))), 5)
                && execute()
                && wait_until(&|| fault::taken(Fault::SaveSlow) == 1, 10)
                && intent().contains(&a.id),
        );
        // UAT-06-B2: while the deletion runs (held in its save) the tab control stays enabled, yet
        // a click on a tab is refused, the instances cannot be chosen, Execute and Back are
        // disabled and a second Execute that reaches the handler does nothing.
        let tab = dialog::control(ids::TAB);
        let refused_before = dialog::page_probes().1;
        let busy = started
            && step(
                "delete_running_keeps_the_tab_enabled_and_refuses_pages_and_a_second_execute",
                wait_until(
                    &|| {
                        !enabled(list())
                            && !enabled(dialog::control(ids::page(1, 1, 0)))
                            && !enabled(dialog::control(ids::page(1, 1, 1)))
                    },
                    5,
                ) && enabled(tab)
                    && click_tab(2)
                    && wait_until(&|| dialog::page_probes().1 > refused_before, 5)
                    && page_of(tab) == 1
                    && execute()
                    && fault::taken(Fault::SaveSlow) == 1,
            );
        if started {
            wake.send(Msg::SendWhileBusy(super::WM_ENDSESSION, 1, 1));
        } else {
            fault::release(Fault::SaveSlow);
            wake.send(Msg::Quit);
        }
        return started && busy;
    }
    let help = t(lang, Key::AdminHelp);
    let wait_help = || wait_until(&|| note() == help, 5);
    ok &= step(
        "delete_unsaved_instance_rejected",
        command(ids::ADD as usize)
            && wait_until(
                &|| list_count(list()) == 3 && selected(list()) == Some(2),
                5,
            )
            && access()
            && !enabled(delete_button())
            && delete()
            && wait_help(),
    );
    ok &= step(
        "delete_dirty_draft_rejected_for_saved_instance",
        post(list(), WM_KEYDOWN, VK_HOME as usize, 0)
            && wait_until(&|| selected(list()) == Some(0), 5)
            && !enabled(delete_button())
            && delete()
            && wait_help()
            && post(list(), WM_KEYDOWN, VK_END as usize, 0)
            && wait_until(&|| selected(list()) == Some(2), 5)
            && command(ids::DISCARD as usize)
            && wait_until(&|| list_count(list()) == 2, 5)
            && post(list(), WM_KEYDOWN, VK_HOME as usize, 0)
            && wait_until(&|| selected(list()) == Some(0), 5)
            && wait_delete(),
    );

    dialog::reserve_confirm_room(100_000);
    ok &= step(
        "delete_unfit_confirmation_refuses_direct_command",
        delete()
            && wait_until(
                &|| {
                    note().contains(&a.id)
                        && note().contains(&a.name)
                        && note().contains(&a.vault_path)
                },
                5,
            )
            && execute()
            && wait_until(&|| notice() == t(lang, Key::AdminConfirmResize), 5)
            && intent().is_empty()
            && outcomes().is_none(),
    );
    dialog::reserve_confirm_room(0);
    let ready = || wait_until(&|| enabled(dialog::control(ids::page(1, 1, 0))), 5);
    let confirm = |id: &str| delete() && wait_until(&|| note().contains(id), 5) && ready();
    let fitted = resize(1300, 870) && ready();
    if !step("delete_confirmation_fits", fitted) {
        wake.send(Msg::Quit);
        return false;
    }
    // UAT-06-B2: the deletion's confirmation: the tab control stays enabled, Execute and Back take
    // the mouse.
    ok &= step(
        "delete_confirmation_buttons_take_the_mouse",
        enabled(dialog::control(ids::TAB))
            && reachable(dialog::control(ids::page(1, 1, 0)))
            && reachable(dialog::control(ids::page(1, 1, 1))),
    );

    // An external change after confirmation reaches the Controller's fresh basis check.
    let mut external = before.clone();
    external.instances[1].name = "Externally edited".into();
    let outcome_is = |want| {
        wait_until(
            &|| outcomes().is_some_and(|report| report.outcome == want),
            10,
        )
    };
    ok &= step(
        "delete_external_edit_refuses_stale_confirmation",
        settings::save(&app_dir, &external).is_ok()
            && execute()
            && outcome_is(DeleteOutcome::SettingsChanged)
            && intent().is_empty(),
    );
    let restored = settings::save(&app_dir, &before).is_ok();

    // The first actual run reaches forget but cannot save. A new confirmation explicitly retries.
    fault::arm(Fault::SettingsReplaceFail, 1);
    ok &= step(
        "delete_failed_save_keeps_intent_and_exposes_retry",
        restored
            && wait_delete()
            && confirm(&a.id)
            && execute()
            && outcome_is(DeleteOutcome::Save(SaveOutcome::Failed))
            && settings() == before
            && intent().contains(&a.id)
            && wait_until(&|| text_of(delete_button()) == t(lang, Key::DeleteRetry), 5),
    );
    ok &= step(
        "delete_retry_converges_and_selects_the_remaining_instance",
        wait_delete()
            && confirm(&a.id)
            && execute()
            && execute()
            && outcome_is(DeleteOutcome::Done)
            && wait_until(
                &|| list_count(list()) == 1 && cell(list(), 0, 0) == b.name,
                5,
            )
            && intent().is_empty()
            && settings().instances == vec![b.clone()]
            && wait_until(
                &|| notice() == fill(lang, Key::DeleteDone, &[("id", &a.id)]),
                5,
            ),
    );

    fault::arm(Fault::SaveUnknown, 1);
    ok &= step(
        "delete_unknown_save_keeps_orphan_and_never_shows_success",
        wait_delete()
            && confirm(&b.id)
            && execute()
            && outcome_is(DeleteOutcome::Save(SaveOutcome::Unknown))
            && settings().instances.is_empty()
            && intent().contains(&b.id)
            && wait_until(
                &|| notice() == fill(lang, Key::DeleteUnknown, &[("id", &b.id)]),
                5,
            ),
    );
    let closed = command(dialog::IDCANCEL)
        && wait_until(
            &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
            8,
        );
    let revision = probes
        .controller
        .lock()
        .unwrap()
        .as_ref()
        .map_or(0, |state| state.revision);
    let reloaded = closed
        && {
            wake.send(Msg::Act(Action::Reload));
            true
        }
        && wait_until(
            &|| {
                probes
                    .controller
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|state| {
                        state.revision > revision && state.settings_invalid.is_none()
                    })
            },
            10,
        )
        && {
            wake.send(Msg::Act(Action::OpenSettingsDialog));
            true
        }
        && wait_until(
            &|| {
                probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN
                    && !dialog::current().is_null()
            },
            10,
        );
    let expected_orphan = fill(lang, Key::OrphanSummary, &[("id", &b.id), ("count", "0")]);
    let recovered = reloaded
        && wait_until(
            &|| notice() == expected_orphan && enabled(dialog::control(ids::RECOVER)),
            10,
        )
        && command(ids::RECOVER as usize)
        && wait_until(
            &|| orphan_outcome() == Some(crate::controller::OrphanRecoveryOutcome::Done),
            20,
        )
        && intent().is_empty()
        && settings().instances.is_empty();
    ok &= step(
        "orphan_intent_requires_explicit_recovery_and_keeps_empty_settings",
        recovered,
    );
    // No additional stage or retry on quit.
    wake.send(Msg::Quit);
    ok
}

pub(super) fn run_admin_end(wake: Wake, log: Option<PathBuf>, probes: Arc<Probes>) -> bool {
    let mut step = stepper(log);
    let lang = Lang::detect();
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| {
            probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN
                && !dialog::current().is_null()
        },
        10,
    );
    let mut ok = step("admin_end_gui_opens", opened);
    if !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "admin_end_access_tab",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0) && wait_until(&|| page_of(tab) == 1, 5),
    );
    let approval = dialog::control(ids::page(1, 6, 1));
    let refresh = dialog::control(ids::page(1, 1, 0));
    ok &= step(
        "admin_end_is_unknown_and_disabled",
        wait_until(
            &|| {
                text_of(approval) == t(lang, Key::AdminStatusUnknown)
                    && !enabled(refresh)
                    && text_of(dialog::control(ids::STATUS))
                        .contains(&t(lang, Key::DialogControllerEnded))
            },
            10,
        ),
    );
    wake.send(Msg::Quit);
    ok
}

/// Controller-end-after-change regression through the product dialog and settlement path.
pub(super) fn run_admin_change_end(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
    revoke: bool,
) -> bool {
    let mut step = stepper(log);
    let lang = Lang::detect();
    let Some(saved) = settings::load(&app_dir)
        .ok()
        .and_then(|settings| settings.instances.first().cloned())
    else {
        step("admin_change_end_saved_fixture", false);
        wake.send(Msg::Quit);
        return false;
    };
    let marker = app_dir.join(format!("stub-approved-{}", saved.id));
    if revoke {
        let _ = std::fs::write(&marker, "1");
    }
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN,
        10,
    );
    let mut ok = step("admin_change_end_opened", opened);
    if !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "admin_change_end_access",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0) && wait_until(&|| page_of(tab) == 1, 5),
    );
    let approval = dialog::control(ids::page(1, 6, 1));
    let expected_status = if revoke {
        Key::AdminThisTarget
    } else {
        Key::AdminNone
    };
    ok &= step(
        "admin_change_end_status_ready",
        wait_until(&|| text_of(approval) == t(lang, expected_status), 10),
    );
    let action = if revoke { 2 } else { 1 };
    let execute = || {
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(1, 1, 0) as usize,
            0,
        )
    };
    ok &= step(
        "admin_change_end_confirmation_before_send",
        post(
            dialog::current(),
            WM_COMMAND,
            ids::page(1, 1, action) as usize,
            0,
        ) && wait_until(
            &|| text_of(dialog::control(ids::page(1, 2, 0))).contains(&saved.name),
            5,
        ),
    );
    fault::arm(Fault::OperationPanic, 1);
    ok &= step("admin_change_end_execute_posted", execute());
    let unknown_result = wait_until(
        &|| {
            probes
                .admin_request
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|request| request.op.changes_state())
                && text_of(approval) == t(lang, Key::AdminStatusUnknown)
                && text_of(dialog::control(ids::page(1, 11, 1))) == t(lang, Key::AdminResultUnknown)
                && text_of(dialog::control(ids::STATUS))
                    .contains(&t(lang, Key::DialogControllerEnded))
        },
        15,
    );
    ok &= step(
        "admin_change_end_unknown_and_controller_ended",
        unknown_result,
    );

    // The pending request is retained for one late correlated answer, but no longer owns a close
    // lock. Closing tears down only this dialog; the UI keeps the request and its Unknown report.
    ok &= step(
        "admin_change_end_cancel_closes",
        post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
            && wait_until(
                &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
                8,
            ),
    );
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let reopened = wait_until(
        &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN,
        10,
    );
    ok &= step("admin_change_end_reopened", reopened);
    if !reopened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    post(tab, WM_KEYDOWN, VK_RIGHT, 0);
    wait_until(&|| page_of(tab) == 1, 5);
    let approval = dialog::control(ids::page(1, 6, 1));
    let last = dialog::control(ids::page(1, 11, 1));
    let grant = dialog::control(ids::page(1, 1, 1));
    ok &= step(
        "admin_change_end_unknown_survives_reopen_and_is_disabled",
        wait_until(
            &|| {
                text_of(approval) == t(lang, Key::AdminStatusUnknown)
                    && text_of(last) == t(lang, Key::AdminResultUnknown)
                    && !enabled(grant)
            },
            5,
        ),
    );
    let request = probes.admin_request.lock().unwrap().clone();
    let Some(request) = request else {
        step("admin_change_end_request_captured", false);
        wake.send(Msg::Quit);
        return false;
    };
    let outcome = if revoke {
        AdminOutcome::Answered(AdminResult::Withdrawn {
            approval: ApprovalEffect::Removed,
        })
    } else {
        AdminOutcome::Answered(AdminResult::Approved {
            generation: "late-generation".into(),
            mode: VaultMode::Plain,
        })
    };
    let report = AdminReport { request, outcome };
    wake.send(Msg::SelfTestAdminReport(report.clone()));
    let expected_result = if revoke {
        Key::AdminResultRevoked
    } else {
        Key::AdminResultApproved
    };
    ok &= step(
        "admin_change_end_late_answer_updates_original_instance_only",
        wait_until(&|| text_of(last) == t(lang, expected_result), 5)
            && text_of(approval) == t(lang, Key::AdminStatusUnknown)
            && !enabled(grant),
    );
    wake.send(Msg::SelfTestAdminReport(report));
    std::thread::sleep(Duration::from_millis(150));
    ok &= step(
        "admin_change_end_duplicate_late_answer_rejected_controller_remains_ended",
        text_of(last) == t(lang, expected_result)
            && text_of(approval) == t(lang, Key::AdminStatusUnknown)
            && !enabled(grant)
            && text_of(dialog::control(ids::STATUS)).contains(&t(lang, Key::DialogControllerEnded)),
    );
    wake.send(Msg::Quit);
    ok
}

/// The pending-status/save-conflict interleaving from review R1-06, through the real dialog and
/// Controller queue. A slow status for A is already running when B is selected and Save conflicts.
pub(super) fn run_admin_save_conflict(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
) -> bool {
    let mut step = stepper(log.clone());
    let lang = Lang::detect();
    let Some(saved) = settings::load(&app_dir).ok() else {
        step("admin_save_conflict_fixture", false);
        wake.send(Msg::Quit);
        return false;
    };
    if saved.instances.len() < 2 {
        step("admin_save_conflict_two_instances", false);
        wake.send(Msg::Quit);
        return false;
    }
    let (a, b) = (saved.instances[0].id.clone(), saved.instances[1].id.clone());
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN,
        10,
    );
    let mut ok = step("admin_save_conflict_dialog_opened", opened);
    if !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    let list = dialog::control(ids::LIST);
    post(tab, WM_KEYDOWN, VK_RIGHT, 0);
    ok &= step(
        "admin_save_conflict_access_tab",
        wait_until(&|| page_of(tab) == 1, 5),
    );
    let record_path = std::env::var_os("MEMOCAMPUS_STUB_ADMIN_RECORD").map(PathBuf::from);
    let status_count = |id: &str| {
        record_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| {
                text.lines()
                    .filter(|line| line.contains("\"op\":\"status\"") && line.contains(id))
                    .count()
            })
            .unwrap_or(0)
    };
    ok &= step(
        "admin_save_conflict_a_status_in_flight",
        wait_until(&|| status_count(&a) == 1, 5),
    );
    ok &= step(
        "admin_save_conflict_selection_a_b_a_b_while_status_pending",
        post(list, WM_KEYDOWN, VK_DOWN, 0)
            && wait_until(&|| selected(list) == Some(1), 2)
            && post(list, WM_KEYDOWN, VK_UP, 0)
            && wait_until(&|| selected(list) == Some(0), 2)
            && post(list, WM_KEYDOWN, VK_DOWN, 0)
            && wait_until(&|| selected(list) == Some(1), 2),
    );
    ok &= step(
        "admin_save_conflict_b_selected_and_save_requested",
        wait_until(&|| selected(list) == Some(1), 5)
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 0, 5)
            && {
                let row = crate::dialog_model::field_row(crate::draft::Field::Description);
                let edit = dialog::control(ids::page(0, row, 1));
                let value: Vec<u16> = "draft on B".encode_utf16().chain([0]).collect();
                !edit.is_null()
                    && unsafe { SendMessageW(edit, WM_SETTEXT, 0, value.as_ptr() as LPARAM) } != 0
                    && post(dialog::current(), WM_COMMAND, ids::APPLY as usize, 0)
                    && wait_until(
                        &|| {
                            log.as_ref()
                                .and_then(|path| std::fs::read_to_string(path).ok())
                                .is_some_and(|text| text.contains("save_sent"))
                        },
                        5,
                    )
            },
    );
    let mut external = saved.clone();
    external.instances[0].description = Some("external writer revision".into());
    ok &= step(
        "admin_save_conflict_external_revision_written",
        settings::save(&app_dir, &external).is_ok(),
    );
    ok &= step(
        "admin_save_conflict_settled_then_latest_b_status_sent",
        wait_until(&|| status_count(&b) == 1, 20)
            && wait_until(
                &|| text_of(dialog::control(ids::page(1, 6, 1))) == t(lang, Key::AdminNone),
                12,
            ),
    );
    wake.send(Msg::Quit);
    ok
}

/// A Controller end while approval is only being confirmed cancels the unsent local ask and
/// restores the dialog layout without opening a change request.
pub(super) fn run_admin_confirm_end(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
) -> bool {
    let mut step = stepper(log);
    let lang = Lang::detect();
    let Some(saved) = settings::load(&app_dir)
        .ok()
        .and_then(|settings| settings.instances.first().cloned())
    else {
        step("admin_confirm_end_fixture", false);
        wake.send(Msg::Quit);
        return false;
    };
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    let opened = wait_until(
        &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_OPEN,
        10,
    );
    let mut ok = step("admin_confirm_end_dialog_opened", opened);
    if !opened {
        wake.send(Msg::Quit);
        return false;
    }
    let tab = dialog::control(ids::TAB);
    post(tab, WM_KEYDOWN, VK_RIGHT, 0);
    let access = dialog::control(ids::page(1, 6, 1));
    let grant = dialog::control(ids::page(1, 1, 1));
    ok &= step(
        "admin_confirm_end_status_ready",
        wait_until(
            &|| page_of(tab) == 1 && text_of(access) == t(lang, Key::AdminNone),
            10,
        ),
    );
    post(
        dialog::current(),
        WM_COMMAND,
        ids::page(1, 1, 1) as usize,
        0,
    );
    ok &= step(
        "admin_confirm_end_confirmation_shown_not_sent",
        wait_until(
            &|| text_of(dialog::control(ids::page(1, 2, 0))).contains(&saved.name),
            5,
        ) && enabled(grant),
    );
    wake.send(Msg::EndOperationsProbe(true));
    let note = dialog::control(ids::page(1, 2, 0));
    ok &= step(
        "admin_confirm_end_confirmation_cleared_fail_closed",
        wait_until(
            &|| {
                text_of(access) == t(lang, Key::AdminNone)
                    && !text_of(note).contains(&saved.name)
                    && !enabled(grant)
                    && text_of(dialog::control(ids::STATUS))
                        .contains(&t(lang, Key::DialogControllerEnded))
            },
            10,
        ),
    );
    ok &= step(
        "admin_confirm_end_cancel_closes_without_mutation",
        post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
            && wait_until(
                &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
                8,
            ),
    );
    wake.send(Msg::Quit);
    ok
}

/// `--selftest-scenario controller-end` / `controller-panic` (review round 1, S2C3-04): the
/// operations thread ends while the dialog is shown, in order or by a panic. Its end is shown in
/// the open dialog (the panic's end notice is lost: the watch timer finds the end by itself); the
/// settings shown stay the last ones read; the supervisors' reports go on reaching the dialog.
pub(super) fn controller_end(
    wake: Wake,
    log: Option<PathBuf>,
    probes: Arc<Probes>,
    panic: bool,
) -> bool {
    let mut step = stepper(log);
    let mut ok = true;
    let lang = Lang::detect();
    let ended = t(lang, Key::DialogControllerEnded);
    let phase = || probes.dialog_phase.load(Ordering::SeqCst);
    let dialog_open = || {
        phase() == DIALOG_OPEN
            && !dialog::current().is_null()
            && !dialog::control(ids::LIST).is_null()
    };
    let statuses = || probes.statuses.lock().unwrap().clone();
    let running = |id: &str| {
        statuses()
            .iter()
            .any(|s| s.id == id && s.snapshot.state == ServerState::Running)
    };
    ok &= step(
        "controller_started",
        wait_until(&|| probes.controller.lock().unwrap().is_some(), 15),
    );
    let all = statuses();
    if all.len() < 2 {
        step("controller_two_instances_configured", false);
        wake.send(Msg::Quit);
        return false;
    }
    let (a, a_name) = (all[0].id.clone(), all[0].saved.name.clone());
    ok &= step(
        "controller_instances_running",
        wait_until(&|| running(&a) && running(&all[1].id), 25),
    );
    // Review round 2 (R2-02): each way is tried alone. In order, the end's notice is the only way
    // (the dialog's watch timer is never set, so it cannot make up for the notice); in the panic,
    // the notice is lost and the watch timer is the only way.
    if !panic {
        fault::arm(Fault::WatchTimerFail, fault::ALWAYS);
    }
    wake.send(Msg::Act(Action::OpenSettingsDialog));
    ok &= step("controller_dialog_opens", wait_until(&dialog_open, 10));
    let status = dialog::control(ids::STATUS);
    let list = dialog::control(ids::LIST);
    ok &= step(
        "controller_dialog_shows_the_file_as_read",
        wait_until(
            &|| text_of(status).starts_with(&t(lang, Key::SettingsInForce)),
            5,
        ),
    );
    if panic {
        fault::arm(Fault::ControllerEndedLost, 1);
    }
    let updates = dialog::updates();
    wake.send(Msg::EndOperationsProbe(panic));
    ok &= step(
        "controller_end_is_shown_in_the_open_dialog",
        wait_until(&|| text_of(status).starts_with(&ended), 10)
            && dialog::updates() > updates
            && dialog_open(),
    );
    if panic {
        ok &= step(
            "controller_end_notice_was_lost_and_found_by_the_watch_timer",
            fault::taken(Fault::ControllerEndedLost) == 1
                && fault::taken(Fault::OperationPanic) == 1,
        );
    } else {
        // No watch timer was set while the dialog was shown: the notice alone drew the end.
        // The timer is let be set again for the rest (the servers watched, the quit).
        ok &= step(
            "controller_end_was_drawn_by_its_notice_with_no_watch_timer",
            fault::taken(Fault::WatchTimerFail) >= 1
                && fault::taken(Fault::ControllerEndedLost) == 0,
        );
        fault::clear(Fault::WatchTimerFail);
    }
    // The last settings read stay shown (never cleared, never said to be current).
    ok &= step(
        "controller_end_keeps_the_last_settings_read",
        list_count(list) == 2 && cell(list, 0, 0) == a_name,
    );
    // The servers are still watched: A crashes and is restarted, and the dialog follows.
    let word = t(lang, Key::StateRunning);
    let pid = statuses()
        .iter()
        .find(|s| s.id == a)
        .and_then(|s| s.snapshot.pid);
    let followed = pid.is_some_and(terminate)
        && wait_until(&|| cell(list, 0, 1) != word, 10)
        && wait_until(&|| cell(list, 0, 1) == word, 25)
        && text_of(status).starts_with(&ended);
    ok &= step(
        "controller_end_leaves_the_servers_watched_and_shown",
        followed,
    );
    // The quit with the dialog shown.
    wake.send(Msg::Quit);
    ok
}
