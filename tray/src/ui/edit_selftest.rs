//! `--selftest-scenario edit` and its variants (Issue #105, Slice 2C-4): the settings dialog's
//! editing, driven the way a person does (text typed into its fields, its buttons clicked, the
//! file picker answered) and read back from its controls, its draft, the settings file and the
//! manager. Runs in an isolated tray with stand-in servers, like every self-test; the settings
//! file is the test's own (`MEMOCAMPUS_APP_DIR`), and the "other editor" that changes it behind the
//! dialog's back is this test, writing it as any program would.
//!
//! Faults (`fault`) arm what a person cannot cause: a slow save, a lost notice, a thread that ends.

use super::gui_selftest::{cell, dpi_changed, focus, list_count, page_of, post, selected, text_of};
use super::{
    append_log, stepper, terminate, wait_until, Msg, Probes, Wake, DIALOG_CLOSED, DIALOG_OPEN,
};
use crate::dialog::{self, ids, PICKED_CANCELLED, PICKED_TAKEN};
use crate::draft::Field;
use crate::fault::{self, Fault};
use crate::i18n::{fill, t, Key, Lang};
use crate::manager::Hold;
use crate::settings::{self, Settings};
use crate::state::ServerState;
use crate::view::{Action, InstanceOp};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindow, PostMessageW, SendMessageW, GW_OWNER, WM_COMMAND, WM_ENDSESSION,
    WM_KEYDOWN,
};

const VK_RETURN: usize = 0x0D;
const VK_DOWN: usize = 0x28;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_LEFT: usize = 0x25;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const BM_CLICK: u32 = 0x00F5;
const BM_GETCHECK: u32 = 0x00F0;

/// Which variant runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Variant {
    /// The whole editing run.
    Full,
    /// The tray's own quit while the file picker is open.
    PickerQuit,
    /// The session's end while the file picker is open.
    PickerSessionEnd,
    /// The operations thread panics after writing a save and before reporting it.
    SavePanic,
    /// The tray's own quit while a file picker is open that cannot be closed: the quit's bound.
    PickerStuck,
    /// The session's end while a file picker is open that cannot be closed: the session's bound.
    PickerStuckSessionEnd,
    /// A save is written and its result is not known, the operations thread alive (review round
    /// 1, S2C4-04 path B): fail closed, then recovered by a reload.
    SaveUnknown,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Types `text` into an edit as a person replacing its whole content would (the edit tells its
/// parent of the change: `EN_CHANGE`).
fn type_into(control: HWND, text: &str) -> bool {
    if control.is_null() {
        return false;
    }
    let text = wide(text);
    // SAFETY: messages to one of the dialog's edits (answered by its thread); the text lives for
    // the call.
    unsafe {
        SendMessageW(control, EM_SETSEL, 0, -1);
        SendMessageW(control, EM_REPLACESEL, 1, text.as_ptr() as LPARAM);
    }
    true
}

/// A click on a button of the dialog, as its own `BN_CLICKED` (`WM_COMMAND` with the button's id).
fn click(id: i32) -> bool {
    post(
        dialog::current(),
        WM_COMMAND,
        id as u16 as WPARAM,
        dialog::control(id) as LPARAM,
    )
}

fn enabled(control: HWND) -> bool {
    // SAFETY: a question about one of the dialog's controls.
    !control.is_null() && unsafe { IsWindowEnabled(control) } != 0
}

/// The open file picker: a dialog window owned by the settings dialog.
fn picker() -> HWND {
    let owner = dialog::current();
    let class = wide("#32770");
    let mut at: HWND = std::ptr::null_mut();
    loop {
        // SAFETY: walks the top-level windows of the dialog class; questions only.
        at = unsafe { FindWindowExW(std::ptr::null_mut(), at, class.as_ptr(), std::ptr::null()) };
        if at.is_null() {
            return at;
        }
        // SAFETY: as above.
        if !owner.is_null() && unsafe { GetWindow(at, GW_OWNER) } == owner {
            return at;
        }
    }
}

/// Cancels the open picker.
fn cancel_picker() -> bool {
    let picker = picker();
    // SAFETY: the picker's Cancel (IDCANCEL), posted.
    !picker.is_null() && unsafe { PostMessageW(picker, WM_COMMAND, 2, 0) } != 0
}

/// The control that edits `field` (the draft's).
fn editor(field: Field) -> HWND {
    let page = crate::dialog_model::field_page(field);
    let row = crate::dialog_model::field_row(field);
    dialog::control(ids::page(page, row, 1))
}

fn browse() -> HWND {
    let row = crate::dialog_model::field_row(Field::TargetVault);
    dialog::control(ids::page(0, row, 4))
}

/// The draft's instance `id`'s text of `field` (from the dialog's own view of its draft).
fn drafted(id: &str, field: Field) -> Option<String> {
    let (_, instances) = dialog::draft_now()?;
    let instance = instances.into_iter().find(|i| i.id == id)?;
    instance.text(field).map(str::to_owned)
}

fn dirty() -> Option<bool> {
    dialog::draft_now().map(|(dirty, _)| dirty)
}

fn notice() -> String {
    text_of(dialog::control(ids::NOTICE))
}

fn file(app_dir: &Path) -> Option<Settings> {
    settings::load(app_dir).ok()
}

fn bytes(app_dir: &Path) -> Option<Vec<u8>> {
    std::fs::read(settings::path(app_dir)).ok()
}

/// Review round 1 (S2C4-04): after a save whose result is not known, nothing starts on the settings
/// the manager had: the dialog closes (Cancel twice: its changes are thrown away only then); a
/// restart of A is refused (its server, on the old settings, keeps running); A's crash is not
/// restarted.
fn fail_closed(
    wake: &Wake,
    probes: &Probes,
    step: &mut impl FnMut(&str, bool) -> bool,
    a: &str,
    name: &str,
) -> bool {
    let status_of = |id: &str| {
        probes
            .statuses
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.id == id)
            .cloned()
    };
    let pid_of = |id: &str| status_of(id).and_then(|s| s.snapshot.pid);
    let state_of = |id: &str| status_of(id).map(|s| s.snapshot.state);
    let gone = || dialog::current().is_null();
    let closed = click(ids::CLOSE)
        && {
            std::thread::sleep(Duration::from_millis(300));
            gone() || click(ids::CLOSE)
        }
        && wait_until(&gone, 10)
        && wait_until(
            &|| probes.dialog_phase.load(Ordering::SeqCst) == DIALOG_CLOSED,
            10,
        );
    let before = pid_of(a);
    wake.send(Msg::InstanceAct(a.to_owned(), InstanceOp::Restart));
    let kept = {
        std::thread::sleep(Duration::from_millis(1500));
        before.is_some() && pid_of(a) == before && state_of(a) == Some(ServerState::Running)
    };
    let crashed = before.is_some_and(terminate)
        && wait_until(&|| state_of(a) != Some(ServerState::Running), 10);
    let not_restarted = crashed && {
        std::thread::sleep(Duration::from_millis(4000));
        state_of(a) != Some(ServerState::Running) && pid_of(a).is_none()
    };
    step(name, closed && kept && not_restarted)
}

pub(super) fn run(
    wake: Wake,
    log: Option<PathBuf>,
    app_dir: PathBuf,
    probes: Arc<Probes>,
    variant: Variant,
) -> bool {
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
    // Open, with its draft made from the file.
    let open = || {
        wake.send(Msg::Act(Action::OpenSettingsDialog));
        wait_until(&dialog_open, 10)
            && wait_until(&|| dirty() == Some(false), 10)
            // Opening the product dialog now also starts its asynchronous publication status.
            // Settle that read-only operation before arming a controller-operation fault for a
            // later Save; otherwise the fault could hit the preceding status request instead.
            && wait_until(
                &|| {
                    let status = text_of(dialog::control(ids::page(1, 6, 1)));
                    status != t(lang, Key::AdminChecking)
                        && status != t(lang, Key::AdminUnchecked)
                },
                10,
            )
    };
    let statuses = || probes.statuses.lock().unwrap().clone();
    let status_of = |id: &str| statuses().into_iter().find(|s| s.id == id);
    let state_of = |id: &str| status_of(id).map(|s| s.snapshot.state);
    let pid_of = |id: &str| status_of(id).and_then(|s| s.snapshot.pid);
    let saved_now = || !dialog::saving_now();

    ok &= step(
        "edit_operations_thread_started",
        wait_until(&|| probes.controller.lock().unwrap().is_some(), 15),
    );
    let Some(on_disk) = file(&app_dir).filter(|s| s.instances.len() >= 2) else {
        step("edit_two_instances_configured", false);
        wake.send(Msg::Quit);
        return false;
    };
    let (a, b) = (on_disk.instances[0].clone(), on_disk.instances[1].clone());
    ok &= step(
        "edit_both_running",
        wait_until(
            &|| {
                state_of(&a.id) == Some(ServerState::Running)
                    && state_of(&b.id) == Some(ServerState::Running)
            },
            25,
        ),
    );
    let list = || dialog::control(ids::LIST);
    // A file the picker can choose: an empty file in the test's own directory (nothing reads it).
    let picked = app_dir.join("picked-target.sqlite3");
    let _ = std::fs::write(&picked, b"");

    match variant {
        Variant::PickerQuit
        | Variant::PickerSessionEnd
        | Variant::PickerStuck
        | Variant::PickerStuckSessionEnd => {
            ok &= step("edit_dialog_opens", open());
            let browse_id = ids::page(0, crate::dialog_model::field_row(Field::TargetVault), 4);
            ok &= step(
                "edit_picker_opens",
                click(browse_id)
                    && wait_until(&|| dialog::picker_open() && !picker().is_null(), 10),
            );
            // Review round 1 (S2C4-01): Browse delivered again by the picker's own loop is
            // refused: no second picker, the open one stays open and owned.
            let (pickers, _) = dialog::pickers();
            let refused_browse = dialog::browse_refused();
            ok &= step(
                "edit_a_second_browse_while_the_picker_is_open_is_refused",
                click(browse_id)
                    && click(browse_id)
                    && wait_until(&|| dialog::browse_refused() == refused_browse + 2, 10)
                    && dialog::pickers().0 == pickers
                    && dialog::picker_open()
                    && !picker().is_null(),
            );
            // Every tray operation is still refused while the picker is open.
            let refused = probes.refused.load(Ordering::SeqCst);
            wake.send(Msg::Act(Action::StartAll));
            ok &= step(
                "edit_operations_refused_while_the_picker_is_open",
                wait_until(&|| probes.refused.load(Ordering::SeqCst) == refused + 1, 10),
            );
            let before = bytes(&app_dir);
            let owner = probes.window.load(Ordering::SeqCst) as HWND;
            let session_end = || {
                // SAFETY: what Windows sends our own window at logoff, posted (twice: a repeated
                // announcement never gives the session more time).
                unsafe {
                    PostMessageW(owner, WM_ENDSESSION, 1, 0);
                    PostMessageW(owner, WM_ENDSESSION, 1, 0);
                }
            };
            if matches!(
                variant,
                Variant::PickerStuck | Variant::PickerStuckSessionEnd
            ) {
                // Nothing can close the picker: the quit goes on, and its bound ends the tray.
                fault::arm(Fault::PickerCloseLost, fault::ALWAYS);
                if variant == Variant::PickerStuck {
                    note("picker_stuck_at_quit");
                    wake.send(Msg::Quit);
                } else {
                    note("picker_stuck_at_session_end");
                    session_end();
                }
                ok &= step(
                    "edit_quit_goes_on_with_a_picker_that_cannot_close",
                    wait_until(&|| probes.quitting.load(Ordering::SeqCst), 10)
                        && bytes(&app_dir) == before,
                );
                return ok;
            } else if variant == Variant::PickerQuit {
                note("picker_open_at_quit");
                wake.send(Msg::Quit);
            } else {
                note("picker_open_at_session_end");
                session_end();
            }
            // The quit goes on: the dialog and its picker go with it; nothing is written.
            ok &= step(
                "edit_quit_goes_on_with_the_picker_open",
                wait_until(&|| probes.quitting.load(Ordering::SeqCst), 10)
                    && wait_until(&|| dialog::current().is_null(), 15)
                    && bytes(&app_dir) == before,
            );
            return ok;
        }
        Variant::SavePanic => {
            ok &= step("edit_dialog_opens", open());
            let described = "written before the thread ended";
            ok &= step(
                "edit_description_typed",
                type_into(editor(Field::Description), described)
                    && wait_until(&|| dirty() == Some(true), 5),
            );
            // The thread panics at the report that follows the save: the save is written, its
            // result never reported.
            fault::arm(Fault::OperationPanic, 1);
            ok &= step(
                "edit_save_whose_result_is_lost_is_said_to_be_not_known",
                click(ids::APPLY)
                    && wait_until(&|| notice() == t(lang, Key::NoticeSaveUnknown), 15)
                    && saved_now()
                    && file(&app_dir)
                        .is_some_and(|s| s.instances[0].description.as_deref() == Some(described))
                    && dirty() == Some(true),
            );
            // Nothing can be saved any more; the draft is kept; the servers are still watched.
            ok &= step(
                "edit_nothing_can_be_saved_once_the_thread_ended",
                wait_until(&|| !enabled(dialog::control(ids::APPLY)), 5)
                    && !enabled(dialog::control(ids::ADD))
                    && !enabled(dialog::control(ids::OK))
                    && enabled(dialog::control(ids::CLOSE))
                    && drafted(&a.id, Field::Description).as_deref() == Some(described),
            );
            ok &= fail_closed(&wake, &probes, &mut step, &a.id, "edit_path_a_fails_closed");
            wake.send(Msg::Quit);
            return ok;
        }
        Variant::SaveUnknown => {
            // B stopped first (operations are refused while the dialog is shown).
            wake.send(Msg::InstanceAct(b.id.clone(), InstanceOp::Stop));
            ok &= step(
                "edit_b_stopped_before",
                wait_until(&|| state_of(&b.id) == Some(ServerState::Stopped), 15),
            );
            ok &= step("edit_dialog_opens", open());
            let moved = app_dir.join("unknown-target.sqlite3");
            let a_pid = pid_of(&a.id);
            fault::arm(Fault::SaveUnknown, 1);
            ok &= step(
                "edit_save_written_but_not_known_with_the_thread_alive",
                type_into(editor(Field::TargetVault), &moved.to_string_lossy())
                    && wait_until(&|| dirty() == Some(true), 5)
                    && click(ids::APPLY)
                    && wait_until(&|| notice() == t(lang, Key::NoticeSaveUnknown), 15)
                    && file(&app_dir).is_some_and(|s| {
                        s.instances[0].vault_path == moved.to_string_lossy()
                    })
                    && dirty() == Some(true)
                    && wait_until(&|| !enabled(dialog::control(ids::APPLY)), 5)
                    && !enabled(dialog::control(ids::OK))
                    // The old target keeps running (never stopped or held by guess).
                    && pid_of(&a.id) == a_pid
                    && status_of(&a.id).is_some_and(|s| s.hold.is_none()),
            );
            ok &= fail_closed(&wake, &probes, &mut step, &a.id, "edit_path_b_fails_closed");
            // B (stopped) cannot be started either, alone or by Start All.
            wake.send(Msg::InstanceAct(b.id.clone(), InstanceOp::Start));
            wake.send(Msg::Act(Action::StartAll));
            ok &= step("edit_nothing_starts_while_the_save_is_not_known", {
                std::thread::sleep(Duration::from_millis(1500));
                state_of(&b.id) == Some(ServerState::Stopped) && pid_of(&b.id).is_none()
            });
            // A reload reads the file: the new target is held (never started), nothing starts.
            let revision = || {
                probes
                    .controller
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|c| c.revision)
            };
            let before = revision();
            wake.send(Msg::Act(Action::Reload));
            ok &= step(
                "edit_a_reload_ends_it_and_the_saved_target_is_held",
                wait_until(&|| revision() > before, 10)
                    && wait_until(
                        &|| {
                            status_of(&a.id).is_some_and(|s| {
                                s.hold == Some(Hold::TargetChanged)
                                    && s.saved.vault_path == moved.to_string_lossy()
                            })
                        },
                        10,
                    )
                    && {
                        std::thread::sleep(Duration::from_millis(1500));
                        state_of(&b.id) == Some(ServerState::Stopped)
                            && state_of(&a.id) != Some(ServerState::Running)
                    },
            );
            // Saving works again in a new dialog.
            ok &= step(
                "edit_saving_works_again_after_the_reload",
                open()
                    && type_into(editor(Field::Description), "after the reload")
                    && click(ids::APPLY)
                    && wait_until(&|| notice() == t(lang, Key::NoticeSaved), 15),
            );
            wake.send(Msg::Quit);
            return ok;
        }
        Variant::Full => {}
    }

    // ---- The draft: typed, kept across instances, pages, updates and DPI; Cancel twice. ----
    ok &= step(
        "edit_dialog_opens_with_a_clean_draft",
        open() && notice() == t(lang, Key::NoticeClean),
    );
    let typed_name = format!("{} edited", a.name);
    ok &= step(
        "edit_typed_name_is_in_the_draft_and_marked_unsaved",
        type_into(editor(Field::Name), &typed_name)
            && wait_until(&|| dirty() == Some(true), 5)
            && drafted(&a.id, Field::Name).as_deref() == Some(typed_name.as_str())
            && wait_until(
                &|| cell(list(), 0, 0) == fill(lang, Key::ListUnsaved, &[("name", &typed_name)]),
                5,
            )
            && notice().starts_with(&fill(lang, Key::NoticeDirty, &[("changes", "")]))
            && enabled(dialog::control(ids::APPLY)),
    );
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "edit_draft_is_kept_across_instances_and_pages",
        post(list(), WM_KEYDOWN, VK_DOWN, 0)
            && wait_until(&|| selected(list()) == Some(1), 5)
            && wait_until(&|| text_of(editor(Field::Name)) == b.name, 5)
            && post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1, 5)
            && post(tab, WM_KEYDOWN, VK_LEFT, 0)
            && wait_until(&|| page_of(tab) == 0, 5)
            && post(list(), WM_KEYDOWN, VK_UP, 0)
            && wait_until(&|| selected(list()) == Some(0), 5)
            && wait_until(&|| text_of(editor(Field::Name)) == typed_name, 5)
            && drafted(&b.id, Field::Name).as_deref() == Some(b.name.as_str()),
    );
    // A's server crashes and is restarted while its name is being typed: the read-only values
    // follow, the typed text and its caret stay.
    let name_box = editor(Field::Name);
    // SAFETY: the caret of the dialog's edit, set and read by its thread.
    unsafe { SendMessageW(name_box, EM_SETSEL, 2, 2) };
    let caret = || {
        let (mut start, mut end) = (0u32, 0u32);
        // SAFETY: as above; the two numbers are ours.
        unsafe {
            SendMessageW(
                name_box,
                EM_GETSEL,
                &mut start as *mut u32 as WPARAM,
                &mut end as *mut u32 as LPARAM,
            )
        };
        (start, end)
    };
    let updates = dialog::updates();
    let restarted = pid_of(&a.id).is_some_and(terminate)
        && wait_until(&|| state_of(&a.id) != Some(ServerState::Running), 10)
        && wait_until(&|| state_of(&a.id) == Some(ServerState::Running), 25);
    ok &= step(
        "edit_runtime_updates_keep_the_typed_text_and_its_caret",
        restarted
            && dialog::updates() > updates
            && text_of(name_box) == typed_name
            && caret() == (2, 2)
            && drafted(&a.id, Field::Name).as_deref() == Some(typed_name.as_str()),
    );
    let dpi = dialog::laid_out_dpi();
    dpi_changed(dpi, 144);
    dpi_changed(144, dpi);
    ok &= step(
        "edit_dpi_changes_keep_the_draft",
        dialog::laid_out_dpi() == dpi
            && text_of(editor(Field::Name)) == typed_name
            && dirty() == Some(true),
    );
    let before = bytes(&app_dir);
    ok &= step(
        "edit_cancel_with_changes_warns_once_and_keeps_the_dialog",
        click(ids::CLOSE)
            && wait_until(&|| notice() == t(lang, Key::NoticeDiscardArmed), 5)
            && dialog_open()
            && dirty() == Some(true),
    );
    ok &= step(
        "edit_cancel_again_discards_and_writes_nothing",
        click(ids::CLOSE) && wait_until(&dialog_gone, 10) && bytes(&app_dir) == before,
    );
    ok &= step(
        "edit_reopened_shows_the_saved_settings",
        open() && text_of(editor(Field::Name)) == a.name,
    );

    // ---- Validation: refused, not written, kept, shown where it is. ----
    ok &= step(
        "edit_invalid_port_is_refused_kept_and_focused",
        type_into(editor(Field::ListenPort), "87a5")
            && wait_until(&|| dirty() == Some(true), 5)
            && click(ids::APPLY)
            && wait_until(&|| notice().contains(&t(lang, Key::ErrPort)), 5)
            && bytes(&app_dir) == before
            && drafted(&a.id, Field::ListenPort).as_deref() == Some("87a5")
            && wait_until(&|| focus() == editor(Field::ListenPort), 5)
            && dialog_open(),
    );
    // Enter in a field never saves (no default button; OK is not IDOK).
    ok &= step(
        "edit_enter_saves_nothing",
        post(editor(Field::ListenPort), WM_KEYDOWN, VK_RETURN, 0)
            && post(dialog::current(), WM_COMMAND, dialog::IDOK, 0)
            && {
                std::thread::sleep(Duration::from_millis(700));
                true
            }
            && bytes(&app_dir) == before
            && dialog_open(),
    );

    // ---- Apply: saved, rebased, applied to the manager, nothing restarted. ----
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .unwrap_or(9431);
    let a_pid = pid_of(&a.id);
    ok &= step(
        "edit_apply_saves_and_the_draft_is_clean_against_the_new_file",
        type_into(editor(Field::ListenPort), &port.to_string())
            && click(ids::APPLY)
            && wait_until(&|| notice() == t(lang, Key::NoticeSaved), 15)
            && saved_now()
            && dirty() == Some(false)
            && file(&app_dir).is_some_and(|s| s.instances[0].listen_port == port)
            && dialog_open(),
    );
    ok &= step(
        "edit_saved_port_reaches_the_manager_and_restarts_nothing",
        wait_until(
            &|| {
                status_of(&a.id).is_some_and(|s| {
                    s.saved.listen_port == port && s.restart_needed && s.snapshot.pid == a_pid
                })
            },
            10,
        ) && state_of(&a.id) == Some(ServerState::Running),
    );
    let after_apply = bytes(&app_dir);
    ok &= step(
        "edit_cancel_after_apply_closes_at_once_and_keeps_what_was_saved",
        click(ids::CLOSE) && wait_until(&dialog_gone, 10) && bytes(&app_dir) == after_apply,
    );

    // ---- Add, take back, add, choose its target, save: added, not started. ----
    ok &= step("edit_reopened_for_add", open());
    let count = |n: usize| wait_until(&|| list_count(list()) == n, 5);
    ok &= step(
        "edit_add_puts_a_new_instance_in_the_draft_only",
        click(ids::ADD)
            && count(3)
            && wait_until(&|| selected(list()) == Some(2), 5)
            && cell(list(), 2, 1) == t(lang, Key::DialogStateNew)
            && dialog::draft_now().is_some_and(|(_, i)| {
                i.len() == 3 && settings::is_instance_id(&i[2].id) && i[2].vault_path.is_empty()
            })
            && enabled(dialog::control(ids::DISCARD))
            && wait_until(&|| focus() == editor(Field::Name), 5)
            && bytes(&app_dir) == after_apply
            && statuses().len() == 2,
    );
    let first_new = dialog::draft_now().and_then(|(_, i)| i.get(2).map(|i| i.id.clone()));
    ok &= step(
        "edit_an_added_instance_can_be_taken_back",
        click(ids::DISCARD)
            && count(2)
            && wait_until(&|| dirty() == Some(false), 5)
            && !enabled(dialog::control(ids::DISCARD)),
    );
    ok &= step(
        "edit_added_again_with_another_id",
        click(ids::ADD)
            && count(3)
            && dialog::draft_now().is_some_and(|(_, i)| Some(i[2].id.clone()) != first_new),
    );
    let new_id = dialog::draft_now()
        .and_then(|(_, i)| i.get(2).map(|i| i.id.clone()))
        .unwrap_or_default();
    ok &= step(
        "edit_saving_without_a_target_is_refused",
        click(ids::APPLY)
            && wait_until(&|| notice().contains(&t(lang, Key::ErrVaultMissing)), 5)
            && bytes(&app_dir) == after_apply,
    );
    // Windows' own picker, for real: opened (in its own modal loop: tray operations are still
    // refused, the supervisors' reports still come), then cancelled: nothing changes.
    let (pickers, _) = dialog::pickers();
    let refused = probes.refused.load(Ordering::SeqCst);
    let opened = enabled(browse())
        && click(ids::page(
            0,
            crate::dialog_model::field_row(Field::TargetVault),
            4,
        ))
        && wait_until(&|| !picker().is_null(), 10);
    wake.send(Msg::Act(Action::StartAll));
    let refused_now = wait_until(&|| probes.refused.load(Ordering::SeqCst) == refused + 1, 10);
    let updates = dialog::updates();
    let reports_go_on =
        pid_of(&b.id).is_some_and(terminate) && wait_until(&|| dialog::updates() > updates, 10);
    ok &= step(
        "edit_picker_cancelled_changes_nothing",
        opened
            && refused_now
            && reports_go_on
            && cancel_picker()
            && wait_until(&|| dialog::pickers() == (pickers + 1, PICKED_CANCELLED), 10)
            && drafted(&new_id, Field::TargetVault).as_deref() == Some(""),
    );
    // A file chosen (the self-test's stand-in for typing into Windows' picker, which is the
    // person's acceptance test): into the draft only.
    dialog::script_pick(picked.to_string_lossy().into_owned());
    ok &= step(
        "edit_picker_chooses_a_file_into_the_draft_only",
        click(ids::page(
            0,
            crate::dialog_model::field_row(Field::TargetVault),
            4,
        )) && wait_until(&|| dialog::pickers() == (pickers + 2, PICKED_TAKEN), 10)
            && drafted(&new_id, Field::TargetVault).as_deref()
                == Some(picked.to_string_lossy().as_ref())
            && wait_until(
                &|| text_of(editor(Field::TargetVault)) == picked.to_string_lossy(),
                5,
            )
            && bytes(&app_dir) == after_apply,
    );
    ok &= step(
        "edit_added_instance_is_saved_and_reaches_the_manager_not_started",
        click(ids::APPLY)
            && wait_until(&|| notice() == t(lang, Key::NoticeSaved), 15)
            && file(&app_dir).is_some_and(|s| {
                s.instances.len() == 3
                    && s.instances[2].id == new_id
                    && !s.instances[2].server_autostart
            })
            && wait_until(&|| status_of(&new_id).is_some(), 10)
            && {
                std::thread::sleep(Duration::from_millis(1500));
                state_of(&new_id) == Some(ServerState::Stopped) && pid_of(&new_id).is_none()
            },
    );

    // ---- Another program changes the file: the save is refused, nothing merged or written. ----
    let mut theirs = file(&app_dir).unwrap_or_default();
    if let Some(other) = theirs.instances.get_mut(1) {
        other.name = format!("{} (theirs)", other.name);
    }
    let written = settings::save(&app_dir, &theirs).is_ok();
    let theirs_bytes = bytes(&app_dir);
    ok &= step(
        "edit_a_change_made_elsewhere_is_a_conflict_and_the_draft_stays",
        written
            && type_into(editor(Field::Description), "mine")
            && wait_until(&|| dirty() == Some(true), 5)
            && click(ids::APPLY)
            && wait_until(&|| notice() == t(lang, Key::NoticeConflictChanged), 15)
            && bytes(&app_dir) == theirs_bytes
            && dirty() == Some(true)
            // The added instance is still the one selected (since its Add).
            && drafted(&new_id, Field::Description).as_deref() == Some("mine"),
    );
    ok &= step(
        "edit_closed_after_the_conflict_writes_nothing",
        click(ids::CLOSE)
            && wait_until(&|| notice() == t(lang, Key::NoticeDiscardArmed), 5)
            && click(ids::CLOSE)
            && wait_until(&dialog_gone, 10)
            && bytes(&app_dir) == theirs_bytes,
    );
    // The person reloads (outside the dialog): the other program's change is in force.
    let revision = || {
        probes
            .controller
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.revision)
    };
    let before_reload = revision();
    wake.send(Msg::Act(Action::Reload));
    ok &= step(
        "edit_reloaded_outside_the_dialog",
        wait_until(&|| revision() > before_reload, 10),
    );

    // ---- The target changes: saved, stopped and held; nothing starts on it. ----
    let moved = app_dir.join("moved-target.sqlite3");
    ok &= step("edit_reopened_for_the_target", open());
    ok &= step(
        "edit_target_typed_stops_nothing_before_it_is_saved",
        type_into(editor(Field::TargetVault), &moved.to_string_lossy())
            && wait_until(&|| dirty() == Some(true), 5)
            && {
                std::thread::sleep(Duration::from_millis(700));
                state_of(&a.id) == Some(ServerState::Running)
                    && status_of(&a.id).is_some_and(|s| s.hold.is_none())
            },
    );
    ok &= step(
        "edit_target_saved_stops_and_holds_the_instance",
        click(ids::APPLY)
            && wait_until(&|| notice() == t(lang, Key::NoticeSavedTargetHeld), 15)
            && wait_until(
                &|| {
                    status_of(&a.id).is_some_and(|s| {
                        s.hold == Some(Hold::TargetChanged)
                            && s.snapshot.state == ServerState::Stopped
                    })
                },
                20,
            )
            && {
                std::thread::sleep(Duration::from_millis(1500));
                state_of(&a.id) == Some(ServerState::Stopped)
            },
    );

    // ---- One save at a time, never closed by the person meanwhile. ----
    fault::arm(Fault::SaveSlow, 1);
    fault::hold(Fault::SaveSlow);
    let held_saves = fault::taken(Fault::SaveSlow);
    let autostart_box = editor(Field::ServerAutostart);
    // SAFETY: a click on the dialog's check box (answered by its thread).
    unsafe { SendMessageW(autostart_box, BM_CLICK, 0, 0) };
    // SAFETY: a question to the same check box.
    let checked = unsafe { SendMessageW(autostart_box, BM_GETCHECK, 0, 0) } == 1;
    ok &= step(
        "edit_check_box_is_in_the_draft",
        wait_until(&|| dirty() == Some(true), 5)
            && dialog::draft_now().is_some_and(|(_, i)| i[0].server_autostart == checked),
    );
    let sent = click(ids::APPLY) && click(ids::APPLY) && click(ids::OK);
    ok &= step(
        "edit_a_save_runs_alone_and_the_dialog_waits_for_it",
        sent && wait_until(&|| fault::taken(Fault::SaveSlow) == held_saves + 1, 10)
            && wait_until(&|| dialog::saving_now(), 5)
            && wait_until(&|| !enabled(dialog::control(ids::APPLY)), 5)
            && !enabled(editor(Field::Name))
            && !enabled(dialog::control(ids::ADD))
            && notice() == t(lang, Key::NoticeSaving),
    );
    ok &= step(
        "edit_cancel_and_escape_never_close_a_dialog_that_saves",
        post(dialog::current(), WM_COMMAND, dialog::IDCANCEL, 0)
            && wait_until(&|| notice() == t(lang, Key::NoticeCloseWhileSaving), 5)
            && {
                std::thread::sleep(Duration::from_millis(500));
                dialog_open()
            },
    );
    fault::release(Fault::SaveSlow);
    ok &= step(
        "edit_the_waiting_save_completes_once",
        wait_until(&|| notice() == t(lang, Key::NoticeSaved), 15)
            && file(&app_dir).is_some_and(|s| s.instances[0].server_autostart == checked)
            && dialog_open(),
    );

    // ---- A lost notice of the request: the watch timer finds it. ----
    fault::arm(Fault::SaveEventLost, 1);
    ok &= step(
        "edit_a_lost_save_request_is_found_by_the_watch_timer",
        type_into(editor(Field::Description), "found by the watch")
            && wait_until(&|| dirty() == Some(true), 5)
            && click(ids::APPLY)
            && wait_until(&|| notice() == t(lang, Key::NoticeSaved), 15)
            && fault::taken(Fault::SaveEventLost) == 1
            && file(&app_dir).is_some_and(|s| {
                s.instances[0].description.as_deref() == Some("found by the watch")
            }),
    );

    // ---- OK: saved, then closed. ----
    ok &= step(
        "edit_ok_saves_then_closes",
        type_into(editor(Field::Description), "saved by OK")
            && wait_until(&|| dirty() == Some(true), 5)
            && click(ids::OK)
            && wait_until(&dialog_gone, 15)
            && file(&app_dir)
                .is_some_and(|s| s.instances[0].description.as_deref() == Some("saved by OK")),
    );
    // The hosts, one per line, typed in the multi-line field: Enter is a new line there.
    ok &= step("edit_reopened_for_the_hosts", open());
    let tab = dialog::control(ids::TAB);
    ok &= step(
        "edit_hosts_one_per_line_are_saved_as_a_list",
        post(tab, WM_KEYDOWN, VK_RIGHT, 0)
            && wait_until(&|| page_of(tab) == 1, 5)
            && type_into(editor(Field::AllowHosts), "a.example:443\r\nb.example:8443")
            && wait_until(&|| dirty() == Some(true), 5)
            && click(ids::OK)
            && wait_until(&dialog_gone, 15)
            && file(&app_dir)
                .is_some_and(|s| s.instances[0].allow_hosts == ["a.example:443", "b.example:8443"]),
    );
    // Nothing was ever written but by a save of the dialog: the logon start is as it was.
    ok &= step(
        "edit_the_logon_start_is_never_changed_by_a_save",
        file(&app_dir).is_some_and(|s| s.autostart == on_disk.autostart),
    );
    let _ = std::fs::remove_file(&picked);
    ok &= step("edit_shown_at_the_quit", open());
    wake.send(Msg::Quit);
    ok
}
