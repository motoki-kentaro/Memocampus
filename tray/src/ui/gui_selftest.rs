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
use crate::dialog::{self, ids};
use crate::dialog_layout::{self as layout};
use crate::fault::{self, Fault};
use crate::i18n::{t, Key, Lang};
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
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetGUIThreadInfo, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SendMessageW, SetWindowPos, GUITHREADINFO, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, WM_COMMAND, WM_DPICHANGED, WM_KEYDOWN, WM_NEXTDLGCTL,
};

/// What the whole process's GDI count may move by without a leak of the dialog (see the steps).
const GDI_SLACK: u32 = 2;

const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;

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

/// Whether a note's whole text fits its control: measured as the static wraps it, with the
/// control's own font and width (review round 1, S2C3-05).
fn note_fits(hwnd: HWND) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        DrawTextW, GetDC, ReleaseDC, SelectObject, DT_CALCRECT, DT_EXPANDTABS, DT_NOPREFIX,
        DT_WORDBREAK,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_GETFONT;
    if hwnd.is_null() {
        return false;
    }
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
        !text.is_empty() && height > 0 && height <= client.bottom
    }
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
                        && visible(access(4, 1))
                        && !visible(general(1, 1))
                        && text_of(access(4, 1)) == t(lang, Key::ValuePublicationUnknown)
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
        note_fits(access(3, 0)) && note_fits(connect(4, 0)),
    );
    // DPI changes (as Windows sends them for another monitor), and back: the font, the layout and
    // the minimum follow; the window, its generation, selection and page stay; one font at a time,
    // and no GDI object is left behind.
    // Round and round: the first round may make what Windows keeps once per DPI (its themes'
    // parts); after it nothing may grow per change. The count is the whole process's (the tray
    // icon's own bitmaps come and go with the servers' states), so a slack of 2 is allowed: a
    // leak of one object per change would add 4 per round, 16 over the rounds measured.
    let mut each = true;
    let mut gdi = Vec::new();
    for _round in 0..5 {
        let mut from = dpi;
        for to in [144, 192, 120, dpi] {
            dpi_changed(from, to);
            each &= dialog::laid_out_dpi() == to
                && wait_until(&|| laid_out(to), 5)
                && dialog::fonts_owned() == fonts_before + 1
                && dialog::current_generation() == generation
                && selected(list) == Some(1)
                && page_of(tab) == 1
                && visible(access(4, 1));
            from = to;
        }
        gdi.push(dialog::gdi_objects());
    }
    note(&format!("gdi_after_dpi_rounds={gdi:?}"));
    ok &= step(
        "gui_dpi_changes_keep_the_window_selection_page_and_one_font",
        each,
    );
    ok &= step(
        "gui_dpi_changes_leave_no_gdi_object",
        gdi.len() == 5 && gdi[4] <= gdi[0] + GDI_SLACK,
    );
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
