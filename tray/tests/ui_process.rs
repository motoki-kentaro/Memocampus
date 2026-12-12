//! The tray application itself (Issue #67, Slice 2): the real `memocampus-tray.exe` in its default
//! mode — tray icon, menu model, message loop — with a stand-in server (`examples/stub_mcp.rs`), an
//! isolated application directory and an **isolated copy of the Run key** under
//! `HKCU\Software\MemocampusTrayTest\<id>`. The user's real Run key is never written: it is only
//! read, before and after, to show that it is unchanged.
//!
//! What this cannot do and does not claim: click a real popup menu or look at the screen. The menu
//! actions are driven through the same message path a click uses (`--selftest`); that the icon
//! looks right, the popup opens and the console never flashes is for the person at the desktop.
//!
//! The tests that start the tray need a Windows desktop session with a notification area. Where the
//! icon cannot be created, or does not appear within 30 seconds, such a test **fails**: it never
//! returns early and passes. A machine without a desktop (a CI runner, a service session) runs
//! `cargo test --features no-desktop` instead: those tests are then `ignored`, which cargo counts
//! and prints as "ignored" in the summary, so "not run" can never be read as "passed".
//! (`cargo test -- --ignored` runs only them.) The registry tests need no desktop and always run.
#![cfg(windows)]

use memocampus_tray::autostart::{self, Approval, Autostart, RunRegistry, WinRegistry, VALUE_NAME};
use memocampus_tray::settings;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

const TRAY: &str = env!("CARGO_BIN_EXE_memocampus-tray");

fn stub() -> PathBuf {
    let exe = Path::new(TRAY)
        .parent()
        .unwrap()
        .join("examples")
        .join("stub_mcp.exe");
    assert!(exe.is_file(), "build the example first: {}", exe.display());
    exe
}

/// A name no other test of this run uses: the clock alone is not enough (two tests starting in the
/// same 100 ns tick got the same directory, and the second tray was refused as already running).
fn unique(name: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "{name}-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("memocampus-tray-ui-{}", unique(name)));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An isolated Run key that is removed again, whatever the test does.
struct Isolated {
    id: String,
    registry: WinRegistry,
}
impl Isolated {
    fn new(name: &str) -> Self {
        let id = unique(name);
        let registry = WinRegistry::isolated(&id).unwrap();
        Self { id, registry }
    }
}
impl Drop for Isolated {
    fn drop(&mut self) {
        let _ = self.registry.remove_isolated();
    }
}

struct Reaped(Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn alive(pid: u32) -> bool {
    // SAFETY: a query about a process by id with the least access; the handle is closed.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        running
    }
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Run {
    child: Reaped,
    app: PathBuf,
    log: PathBuf,
    starts: PathBuf,
    _dir: Temp,
    /// Held while a run that uses the desktop (a menu, the settings dialog, the file picker, the
    /// foreground) exists: the last field, so it is released only after the process was ended and
    /// its directory removed.
    _desktop: Option<std::sync::MutexGuard<'static, ()>>,
}

/// Slice 2C-4, review round 1 (S2C4-09): the runs that use the desktop (they open a menu, the
/// settings dialog or its file picker, or bring a window to the front) take turns, one at a time
/// within this test binary: one run's window taking the foreground ends another's menu loop. The
/// other runs, and every test without a tray, stay parallel. A test that fails or panics releases
/// it with its `Run`; a poisoned lock is taken over (one failure never fails the next tests). Runs
/// of other test binaries or other `cargo test` processes at the same time are not covered.
static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The self-test scenarios that use no menu, no dialog and no foreground.
const OFF_DESKTOP: [&str; 3] = ["unresponsive", "close-while-busy", "session-end-while-busy"];

fn uses_desktop(extra: &[&str]) -> bool {
    let scenario = extra
        .iter()
        .position(|arg| *arg == "--selftest-scenario")
        .and_then(|at| extra.get(at + 1));
    extra.contains(&"--selftest") && !scenario.is_some_and(|name| OFF_DESKTOP.contains(name))
}

impl Run {
    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// Starts the tray in its default (UI) mode with a stand-in server in `mode`.
fn tray(mode: &str, registry: &Isolated, extra: &[&str], app: Option<&Path>) -> Run {
    let desktop = uses_desktop(extra).then(|| {
        DESKTOP
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    let dir = Temp::new("run");
    let app_dir = app
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.0.join("app"));
    fs::create_dir_all(&app_dir).unwrap();
    let (log, starts) = (dir.0.join("tray.log"), dir.0.join("starts.txt"));
    let admin_gui = extra.iter().any(|arg| {
        matches!(
            *arg,
            "gui"
                | "gui-admin"
                | "gui-admin-quit"
                | "gui-admin-end"
                | "gui-admin-unknown"
                | "gui-admin-change-end"
                | "gui-admin-revoke-end"
                | "gui-admin-save-conflict"
                | "gui-admin-confirm-end"
                | "gui-admin-guards"
                | "gui-delete"
                | "gui-delete-session-end"
                | "controller-end"
                | "controller-panic"
                | "edit"
                | "edit-picker-quit"
                | "edit-picker-session-end"
                | "edit-save-panic"
                | "edit-picker-stuck"
                | "edit-picker-stuck-session-end"
                | "edit-save-unknown"
        )
    });
    let tray_exe = if admin_gui {
        let exe = dir.0.join("memocampus-tray.exe");
        fs::copy(TRAY, &exe).unwrap();
        let host = Path::new(TRAY)
            .parent()
            .unwrap()
            .join("examples")
            .join("stub_admin.exe");
        assert!(
            host.is_file(),
            "build the example first: {}",
            host.display()
        );
        fs::copy(host, dir.0.join("memocampus-native-host.exe")).unwrap();
        exe
    } else {
        PathBuf::from(TRAY)
    };
    let mut command = Command::new(tray_exe);
    if admin_gui {
        command.env("MEMOCAMPUS_STUB_ADMIN_RECORD", dir.0.join("admin.jsonl"));
        if extra.contains(&"gui-admin-quit") {
            command.env("MEMOCAMPUS_STUB_ADMIN_MODE", "no-read");
        }
        if extra.contains(&"gui-admin-unknown") {
            command.env("MEMOCAMPUS_STUB_ADMIN_GRANT_MODE", "apply-then-crash");
        }
        if extra.contains(&"gui-admin-save-conflict") {
            command.env("MEMOCAMPUS_STUB_ADMIN_MODE", "slow");
        }
    }
    let child = command
        .arg("--log")
        .arg(&log)
        .arg("--registry-root")
        .arg(&registry.id)
        .arg("--mcp-exe")
        .arg(stub())
        .args([
            "--mcp-arg",
            "--stub",
            "--mcp-arg",
            mode,
            "--mcp-arg",
            "--stub-pid-file",
            "--mcp-arg",
        ])
        .arg(&starts)
        .args(extra)
        .env("MEMOCAMPUS_APP_DIR", &app_dir)
        .env("LOCALAPPDATA", dir.0.join("localappdata"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Run {
        child: Reaped(child),
        app: app_dir,
        log,
        starts,
        _dir: dir,
        _desktop: desktop,
    }
}

/// Waits for the tray to exit, at most `seconds`: a tray that never finishes its quit is a failure
/// of the test (and is ended), never a test that hangs.
fn exit_within(run: &mut Run, seconds: u64) -> std::process::ExitStatus {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = run.child.0.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= until {
            let _ = run.child.0.kill();
            let _ = run.child.0.wait();
            panic!("the tray did not exit within {seconds} s: {}", run.log());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn server_pids(run: &Run) -> Vec<u32> {
    fs::read_to_string(&run.starts)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            line.split_whitespace()
                .next()?
                .strip_prefix("pid=")?
                .parse()
                .ok()
        })
        .collect()
}

/// Waits for the tray's icon. A missing notification area or a timeout is a failure of the test,
/// not a reason to skip it.
fn require_icon(run: &Run) {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let log = run.log();
        if log.contains("tray_icon=created") {
            return;
        }
        assert!(
            !log.contains("exit=no_tray_icon"),
            "the tray could not create its icon (is there a desktop with a notification area? \
             on a machine without one use `--features no-desktop`): {log}"
        );
        assert!(
            Instant::now() < until,
            "no tray icon within 30 seconds: {log}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn real_run_value() -> Option<String> {
    WinRegistry::user().run_value().unwrap()
}

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

/// An isolated application directory whose settings name two instances, "Alpha" (A) and "Beta" (B),
/// both starting with the tray unless `b_autostart` is off. Their targets are files that need not
/// exist: the stand-in server reads nothing.
fn app_with_two(dir: &Temp, b_autostart: bool) -> PathBuf {
    let app = dir.0.join("app");
    fs::create_dir_all(&app).unwrap();
    let instance = |id: &str, name: &str, port: u16, server_autostart: bool| settings::Instance {
        id: id.into(),
        name: name.into(),
        description: None,
        vault_path: dir
            .0
            .join(format!("{name}.sqlite3"))
            .to_string_lossy()
            .into_owned(),
        listen_port: port,
        allow_hosts: Vec::new(),
        server_autostart,
    };
    settings::save(
        &app,
        &settings::Settings {
            instances: vec![
                instance(A, "Alpha", 8765, true),
                instance(B, "Beta", 8766, b_autostart),
            ],
            ..settings::Settings::default()
        },
    )
    .unwrap();
    app
}

/// The instance each start of the stand-in was for.
fn started_instances(run: &Run) -> Vec<String> {
    fs::read_to_string(&run.starts)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix("instance="))
                .map(str::to_owned)
        })
        .collect()
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_scripted_menu_actions_drive_the_server_and_the_settings_and_the_tray_quits_cleanly() {
    let real_before = real_run_value();
    let registry = Isolated::new("selftest");
    // Another application's entry in the same (isolated) Run key must come through untouched.
    registry
        .registry
        .put_other("SomeOtherApp", "\"C:\\Other\\other.exe\" --flag")
        .unwrap();
    let apps = Temp::new("selftest-app");
    let app = app_with_two(&apps, true);
    let mut run = tray("serve", &registry, &["--selftest"], Some(&app));
    require_icon(&run);
    let status = exit_within(&mut run, 240);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "both_running_after_start",
        "stop_one_leaves_the_other",
        "stays_stopped_after_manual_stop",
        "start_one",
        "restart_one_new_process",
        "restart_notice_after_edit",
        "restart_applies_edit_and_clears_notice",
        "target_change_holds_and_stops",
        "held_instance_does_not_start",
        "stop_all",
        "start_all_skips_the_held_instance",
        "toggle_autostart",
        "toggle_autostart_back",
        "menu_loop_seen_by_the_tray",
        "rebuild_deferred_while_the_menu_is_open",
        "rebuild_done_once_the_menu_closed",
        // Slice 2C-2: the settings dialog.
        "dialog_opens",
        "dialog_not_doubled",
        "operations_refused_while_dialog_open",
        "crash_restarts_while_dialog_open",
        "dialog_enter_does_not_close",
        "dialog_closes_with_close_button",
        "operations_accepted_after_dialog_closed",
        "dialog_closes_with_cancel",
        "dialog_closes_with_escape",
        "dialog_closes_with_wm_close",
        "dialog_changes_no_file",
        "one_dialog_window_each_time_none_left",
        // Review round 1: lost and refused notifications, failing window calls.
        "dialog_creation_post_failure_is_scheduled_again",
        "dialog_creation_lost_on_its_way_is_scheduled_again",
        "dialog_made_without_its_report_is_seen_open",
        "dialog_failed_without_its_report_is_closed_and_operations_accepted",
        "dialog_destruction_post_failure_closes_at_once",
        "dialog_destruction_and_its_report_lost_still_close",
        "first_operation_after_an_unreported_end_is_accepted",
        "dialog_that_cannot_be_destroyed_keeps_operations_refused_and_is_shown_open_again",
        "reports_of_an_earlier_dialog_change_nothing",
        "other_button_notifications_do_not_close",
        "one_window_at_most_none_left_after_the_faults",
        "icon_loss_injected",
        "refused_update_is_not_counted_as_drawn",
        "retries_are_bounded_then_wait",
        "latest_state_is_drawn_after_taskbar_created",
        "running_before_quit",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    // F-08: the tray watched the menu's modal loop through the icon's window, deferred the rebuild
    // while the menu was open, and built the new menu only after it had closed.
    let watched = log
        .find("menu_loop_watch=true")
        .expect("the loop is watched");
    let deferred = log
        .find("menu_rebuild_deferred menu_open=true")
        .unwrap_or_else(|| panic!("no deferred rebuild: {log}"));
    let closed = log[deferred..]
        .find("menu_closed")
        .map(|at| deferred + at)
        .unwrap_or_else(|| panic!("the menu never closed: {log}"));
    let rebuilt = log[closed..]
        .find("menu_built build=")
        .map(|at| closed + at)
        .unwrap_or_else(|| panic!("no rebuild after the menu closed: {log}"));
    assert!(
        watched < deferred && deferred < closed && closed < rebuilt,
        "{log}"
    );
    assert!(
        !log[deferred..closed].contains("menu_built"),
        "nothing was rebuilt while the menu was open: {log}"
    );
    // The tray took its language from this user's Windows UI language (Issue #78): there is no way
    // to choose it, so the run shows what this machine is set to.
    let language = memocampus_tray::i18n::Lang::detect().code();
    assert!(
        log.contains(&format!("ui_language={language}\n"))
            || log.contains(&format!("ui_language={language}\r\n")),
        "{log}"
    );

    // The states, in the order the supervisor reported them, and what each would show.
    let states: Vec<&str> = log.lines().filter(|l| l.starts_with("state=")).collect();
    let kinds: Vec<&str> = states
        .iter()
        .map(|l| &l["state=".len()..l.find(' ').unwrap()])
        .collect();
    // Starting is reported once, or twice when the pid is learned in a separate report: both are
    // fine. What matters is that Running comes only after Starting.
    let running = kinds.iter().position(|k| *k == "Running").expect("Running");
    assert!(
        running >= 1 && kinds[..running].iter().all(|k| *k == "Starting"),
        "{kinds:?}"
    );
    for expected in ["Stopping", "Stopped"] {
        assert!(kinds.contains(&expected), "{kinds:?}");
    }
    let views: Vec<&str> = log.lines().filter(|l| l.starts_with("view ")).collect();
    let find = |text: &str| views.iter().any(|v| v.contains(text));
    assert!(find("icon=Running") && find("icon=Stopped"), "{views:?}");
    assert!(find("icon=Starting"), "{views:?}");
    // The held instance makes the icon red; each instance's items follow its own state.
    assert!(find("icon=Error"), "{views:?}");
    let items: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("view_instance "))
        .collect();
    let item = |id: &str, text: &str| items.iter().any(|v| v.contains(id) && v.contains(text));
    assert!(item(A, "start=false stop=true restart=true"), "{items:?}");
    assert!(item(A, "start=true stop=false restart=false"), "{items:?}");
    assert!(
        item(B, "start=false stop=false restart=false note=\"Target"),
        "the held instance offers no start: {items:?}"
    );
    // Both instances were started with their own ids; B never on its moved target.
    let started = started_instances(&run);
    assert!(
        started.iter().any(|id| id == A) && started.iter().any(|id| id == B),
        "{started:?}"
    );
    assert!(
        !fs::read_to_string(&run.starts).unwrap().contains(".moved"),
        "never started on the changed target"
    );

    // The icon is in the notification area, and comes back when the shell announces a new taskbar.
    assert!(
        log.contains("icon_rect_before=true icon_rect_after_taskbar_created=true"),
        "{log}"
    );
    // The icon was really removed from the notification area (NIM_DELETE), the updates that followed
    // were refused and logged, and after the new-taskbar message the latest state was drawn and the
    // icon is back. (That the pixels are right is for the person at the desktop.)
    let lost = log
        .find("inject_icon_loss removed=true")
        .unwrap_or_else(|| panic!("the icon was not removed: {log}"));
    assert!(log[lost..].contains("icon_rect_after=false"), "{log}");
    let after_loss = &log[lost..];
    // With an instance held for its changed target the icon stays red through the stop, so the
    // update the shell refuses may be the tooltip's alone.
    let refused = ["icon_update_failed", "tooltip_update_failed"]
        .iter()
        .filter_map(|line| after_loss.find(line))
        .min()
        .unwrap_or_else(|| panic!("no refused update after the loss: {log}"));
    let recovered = after_loss
        .find("taskbar_created")
        .unwrap_or_else(|| panic!("the tray did not see the new taskbar: {log}"));
    assert!(refused < recovered, "{log}");
    // S2-09: while the shell refuses, the tray retried exactly six times after the last state it
    // was asked to draw, then gave up and waited; no seventh retry follows.
    let until_taskbar = &after_loss[..recovered];
    let gave_up = until_taskbar
        .rfind("render_gave_up")
        .unwrap_or_else(|| panic!("the retries never ran out: {log}"));
    let since_last_state = until_taskbar[..gave_up]
        .rsplit_once("\nview ")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("no state change before giving up: {log}"));
    assert_eq!(
        since_last_state.matches("render_retry").count(),
        6,
        "six retries, not seven: {log}"
    );
    assert_eq!(
        until_taskbar[gave_up..].matches("render_retry").count(),
        0,
        "nothing retries after giving up: {log}"
    );
    assert!(
        after_loss.contains("probe icon_rect_now=true"),
        "the icon is back in the notification area: {log}"
    );
    // A clean quit: the same process ended by Quit, no server left, and the operations thread had
    // finished too: a write accepted right before Quit ran to its end (S2-08).
    assert!(
        log.contains("quit_begin")
            && log.contains("quit_done supervisor=stopped controller=completed")
            && log.contains("exit=done")
            && !log.contains("quit_incomplete"),
        "{log}"
    );
    assert!(
        log.contains("selftest quit_with_write_in_flight expect_autostart=Some(false)"),
        "{log}"
    );
    // Slice 2C-2: while the dialog was shown, each refused operation was logged as refused and none
    // was carried out; every dialog window was destroyed, none is left at the exit.
    let opened = log
        .find("dialog_opened generation=1")
        .unwrap_or_else(|| panic!("{log}"));
    // Its end is seen by its own report or, if another message came first, by the check that
    // its window is gone: either way only once the window was destroyed.
    let closed = ["dialog_destroyed generation=1", "dialog_gone generation=1"]
        .iter()
        .filter_map(|end| log[opened..].find(end))
        .min()
        .map(|at| opened + at)
        .unwrap_or_else(|| panic!("{log}"));
    let shown = &log[opened..closed];
    assert_eq!(shown.matches("refused=dialog_open").count(), 7, "{shown}");
    for carried_out in [
        "action=Stop instance=",
        "action=Restart instance=",
        "action=CopyId",
        "action=StopAll",
        "action=Reload",
        "action=ToggleAutostart",
        "action=Quit",
        "quit_begin",
    ] {
        assert!(
            !shown.lines().any(|line| line.starts_with(carried_out)),
            "{carried_out} while the dialog was shown: {shown}"
        );
    }
    assert!(
        log.contains("dialog_windows made=12 alive=0 peak=1"),
        "{log}"
    );
    // Review round 1: each fault was recovered by what the tray saw, not by another message.
    for recovered in [
        // A post refused, a creation lost on its way: scheduled again.
        "dialog_create_lost generation=",
        // A window made, its report lost.
        "recovered=report_lost",
        // A failed creation, its report lost.
        "seen=Failed",
        // The destruction's post refused: destroyed at once.
        "dialog_destroy_direct generation=",
        // The destruction lost, or DestroyWindow failing: destroyed again...
        "dialog_destroy_retry generation=",
        // ...and, while it keeps failing, shown open again.
        "dialog_close_failed generation=",
        // A window gone, its report lost.
        "seen=Gone",
    ] {
        assert!(log.contains(recovered), "{recovered}: {log}");
    }
    assert!(
        log.contains("reason=not_run") && log.contains("reason=post"),
        "a lost and a refused creation, both scheduled again: {log}"
    );
    for pid in server_pids(&run) {
        wait_until("the stand-in server to be gone", || !alive(pid));
    }

    // The tray made no approval, no token and no instance directory (Issue #105, Slice 2B): what is
    // in the application directory is its own settings file, and the log folder at most.
    let mut made: Vec<String> = fs::read_dir(&run.app)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    made.sort();
    made.retain(|name| name != "logs");
    assert_eq!(made, [settings::FILE_NAME], "{made:?}");
    // The toggles went to the file, and the registry is the isolated copy: the first toggle turned
    // auto-start off, the second on again, and the one in flight when Quit came off again.
    let saved = settings::load(&run.app).unwrap();
    assert!(
        !saved.autostart,
        "toggled three times, the last one finished before the quit"
    );
    assert_eq!(
        saved.instances.len(),
        2,
        "the instances the self-test wrote are kept"
    );
    let exe = Path::new(TRAY).canonicalize().unwrap();
    assert_eq!(
        autostart::status(&registry.registry, &exe),
        Autostart::NotRegistered
    );
    assert_eq!(
        registry.registry.other("SomeOtherApp").unwrap().as_deref(),
        Some("\"C:\\Other\\other.exe\" --flag"),
        "another application's Run entry is not touched"
    );
    // And the user's real Run key was not written at all.
    assert_eq!(real_run_value(), real_before, "the real Run key changed");
}

/// Slice 2C-2: the tray's own quit (the `--run-seconds` timer, as the session's end or WM_CLOSE
/// would) is carried out while the settings dialog is shown, and the menu's Quit is not: the
/// dialog goes with the quit, every server is stopped in order, and no dialog window is left.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_tray_quits_cleanly_while_the_settings_dialog_is_shown() {
    let registry = Isolated::new("dialog-quit");
    let apps = Temp::new("dialog-quit-app");
    let app = app_with_two(&apps, true);
    let settings_before = fs::read(settings::path(&app)).unwrap();
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--run-seconds", "10"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "servers_running",
        "dialog_open_before_quit",
        "user_quit_refused_while_dialog_open",
        "internal_quit_while_dialog_open",
        "wake_ups_were_lost",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert_eq!(
        log.matches("refused=dialog_open action=Quit").count(),
        2,
        "{log}"
    );
    // The quit began with the dialog shown, destroyed it, and finished cleanly.
    let began = log.find("quit_begin").unwrap_or_else(|| panic!("{log}"));
    assert!(
        log[..began].contains("dialog_destroy reason=quit generation=1"),
        "{log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed")
            && log.contains("exit=done")
            && !log.contains("quit_incomplete"),
        "{log}"
    );
    assert!(
        log.contains("dialog_windows made=1 alive=0 peak=1"),
        "{log}"
    );
    // Review round 1 (F-05): every wake-up was lost from the run's own quit on; the watch timer
    // alone found the quit, the servers' reports and the quit's report.
    assert!(log.contains("quit_done_via=watch_timer"), "{log}");
    for pid in server_pids(&run) {
        wait_until("the stand-in server to be gone", || !alive(pid));
    }
    assert_eq!(
        fs::read(settings::path(&app)).unwrap(),
        settings_before,
        "showing the dialog changed no setting"
    );
}

/// Review round 1 (F-01, F-03): the operations thread's start (the first run and the first reading)
/// is slow and then panics, and the watch timer cannot be set. The dialog asked for meanwhile is
/// not made while the start runs; it is made once the thread ended, with no other message than the
/// thread's own end notice; and the quit reports that end exactly as it was (an incomplete quit).
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_dialog_asked_for_while_the_operations_thread_starts_waits_for_it_and_opens_once_it_ended() {
    let registry = Isolated::new("dialog-start");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "start"],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "the thread panicked: {log}");
    for step in [
        "dialog_waits_for_the_start",
        "operations_refused_while_the_dialog_is_asked_for",
        "dialog_opens_once_the_start_ended_without_another_message",
        "dialog_shows_what_changed_while_it_was_asked_for",
        "dialog_closes",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(log.contains("watch_timer_failed"), "{log}");
    let waited = log
        .find("dialog_waits menu_closed=true operations_idle=false")
        .unwrap_or_else(|| panic!("{log}"));
    let ended = log
        .find("operations_thread_ended early=true exit=panicked sent=1 done=0")
        .unwrap_or_else(|| panic!("{log}"));
    let posted = log
        .find("dialog_create_posted generation=1")
        .unwrap_or_else(|| panic!("{log}"));
    assert!(waited < ended && ended < posted, "{log}");
    assert_eq!(
        log[..posted].matches("refused=dialog_requested").count(),
        6,
        "every user operation refused while asked for: {log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=panicked")
            && log.contains("exit=incomplete"),
        "{log}"
    );
    assert!(
        log.contains("dialog_windows made=1 alive=0 peak=1"),
        "{log}"
    );
}

/// Review round 1 (F-01, F-05): an operation's thread panics while the dialog waits for that
/// operation, with no watch timer: the dialog is made once the thread ended. Then the quit's
/// report loses its wake-up, still with no watch timer: the quit thread wakes the window again by
/// itself, and the quit finishes (reported as incomplete, for the panic).
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn an_operations_thread_that_panics_releases_the_dialog_and_a_lost_quit_wake_up_is_made_up_for() {
    let registry = Isolated::new("dialog-operations");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "operations"],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "the thread panicked: {log}");
    for step in [
        "operations_thread_started",
        "dialog_waits_for_the_operation",
        "dialog_opens_once_the_operations_thread_ended_without_another_message",
        "dialog_says_the_settings_are_not_read_any_more",
        "dialog_closes",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    // It waited for the operation in flight, and was made only once the thread had ended.
    let waited = log
        .find("dialog_waits menu_closed=true operations_idle=false")
        .unwrap_or_else(|| panic!("{log}"));
    let ended = log
        .find("operations_thread_ended early=true exit=panicked sent=2 done=1")
        .unwrap_or_else(|| panic!("{log}"));
    let opened = log
        .find("dialog_opened generation=1")
        .unwrap_or_else(|| panic!("{log}"));
    assert!(waited < ended && ended < opened, "{log}");
    let lost = log
        .find("quit_done_wake_lost injected=true")
        .unwrap_or_else(|| panic!("{log}"));
    let done = log
        .find("quit_done_via=wake")
        .unwrap_or_else(|| panic!("{log}"));
    assert!(lost < done, "{log}");
    assert!(
        !log.contains("reason=ui_unresponsive"),
        "a finite run of lost wake-ups is recovered from, the bound never ends it: {log}"
    );
    assert!(
        log.contains("watch_timer_failed")
            && log.contains("quit_done supervisor=stopped controller=panicked")
            && log.contains("exit=incomplete"),
        "{log}"
    );
    assert!(
        log.contains("dialog_windows made=1 alive=0 peak=1"),
        "{log}"
    );
}

/// Review round 2 (R2-F1): the notices of a menu loop's end are lost or cannot be posted. The
/// watch settles the loop's end (only while closing, never a loop that runs, never by an earlier
/// loop's notice), the dialog waiting for it is made, a request nothing can confirm the end for is
/// dropped, and a quit with a menu whose notice is lost finishes in order, not by its deadline.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_lost_menu_end_notice_is_made_up_for_and_never_leaves_the_dialog_waiting() {
    let registry = Isolated::new("dialog-menu");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "menu"],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 120);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "operations_thread_started",
        "dialog_is_made_although_the_first_notice_was_lost",
        "dialog_is_made_although_the_second_notice_was_lost",
        "dialog_is_made_although_the_second_notice_was_not_posted",
        "dialog_request_is_dropped_when_nothing_can_confirm_the_menu_end",
        "the_menu_settles_with_the_next_loop_end",
        "a_menu_opened_again_is_never_settled_by_the_watch",
        "an_earlier_loops_notice_settles_nothing",
        "a_kept_notice_that_cannot_be_posted_is_made_up_for_by_the_watch",
        "quit_with_the_menu_open",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    for seen in [
        "menu_closed_recovered exit=",
        "menu_closed ignored=earlier_loop",
        "menu_close_unconfirmed",
        "dialog_request_dropped reason=menu_close_unconfirmed",
        "deferred_post_failed message=",
    ] {
        assert!(log.contains(seen), "{seen}: {log}");
    }
    // The quit with the menu open: the lost end was made up for, the quit finished in order.
    let began = log.find("quit_begin").unwrap_or_else(|| panic!("{log}"));
    assert!(
        log[began..].contains("menu_closed_recovered exit="),
        "{log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed")
            && log.contains("exit=done")
            && !log.contains("menu_close_timeout")
            && !log.contains("quit_incomplete"),
        "{log}"
    );
    assert!(log.contains("alive=0 peak=1"), "{log}");
}

/// Review round 2 (R2-F2): the quit's report and every wake-up after it are lost, and the watch
/// timer cannot be set. The UI never takes the report; the quit thread ends the process after its
/// bound as an incomplete quit (exit 7), and nothing of the UI's finishing ran.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_quit_whose_report_is_never_taken_ends_as_incomplete_after_its_bound() {
    let registry = Isolated::new("dialog-unresponsive");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "unresponsive"],
        None,
    );
    require_icon(&run);
    let started = Instant::now();
    let status = exit_within(&mut run, 60);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    assert!(
        log.contains("quit_done_wakes_all_lost injected=true")
            && log.contains("quit_incomplete reason=ui_unresponsive")
            && log.contains("exit=incomplete"),
        "{log}"
    );
    assert!(
        !log.contains("quit_done_via=") && !log.contains("exit=done"),
        "the UI never took the report: {log}"
    );
    // About ten seconds of nudges after the report, never unbounded.
    assert!(started.elapsed() < Duration::from_secs(40), "{log}");
}

/// Review round 2 (R2-F3): `WM_CLOSE` reaches the window while the UI is borrowed. It is not lost:
/// an operation handled after it is refused, and the quit is carried out as soon as the borrow
/// ended, in order.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_close_that_comes_while_the_ui_is_busy_is_carried_out_and_nothing_starts_after_it() {
    let registry = Isolated::new("close-busy");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "close-while-busy"],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 60);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    let sent = log
        .find("probe send_while_busy message=0x10")
        .unwrap_or_else(|| panic!("{log}"));
    let refused = log
        .find("refused=quit_asked action=StartAll")
        .unwrap_or_else(|| panic!("{log}"));
    let deferred = log
        .find("close_deferred")
        .unwrap_or_else(|| panic!("{log}"));
    let began = log.find("quit_begin").unwrap_or_else(|| panic!("{log}"));
    assert!(
        sent < refused && refused < deferred && deferred < began,
        "{log}"
    );
    assert!(
        !log.lines().any(|line| line.starts_with("action=StartAll")),
        "nothing carried out after the close: {log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed")
            && log.contains("exit=done"),
        "{log}"
    );
}

/// Review round 2 (R2-F3): the session's end reaches the window while the UI is borrowed. One that
/// is called off (`wparam` 0) changes nothing; the real one is kept, an operation after it is
/// refused, and the session's end is handled as soon as the borrow ended, within the 2.5 s bound
/// counted from when it came.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_session_end_that_comes_while_the_ui_is_busy_is_handled_within_its_bound() {
    let registry = Isolated::new("session-busy");
    let mut run = tray(
        "serve",
        &registry,
        &[
            "--selftest",
            "--selftest-scenario",
            "session-end-while-busy",
        ],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 60);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    // The one called off: no quit, and the operation after it was carried out.
    let off = log
        .find("probe send_while_busy message=0x16 wparam=0")
        .unwrap_or_else(|| panic!("{log}"));
    let real = log
        .find("probe send_while_busy message=0x16 wparam=1")
        .unwrap_or_else(|| panic!("{log}"));
    assert!(log[off..real].contains("action=StartAll"), "{log}");
    assert!(!log[..real].contains("quit_begin"), "{log}");
    let refused = log
        .find("refused=quit_asked action=StartAll")
        .unwrap_or_else(|| panic!("{log}"));
    let deferred = log
        .find("session_end_deferred")
        .unwrap_or_else(|| panic!("{log}"));
    let began = log.find("quit_begin").unwrap_or_else(|| panic!("{log}"));
    assert!(
        real < refused && refused < deferred && deferred < began,
        "{log}"
    );
    assert_eq!(log.matches("quit_begin").count(), 1, "once: {log}");
    let waited: u64 = log
        .split("session_end_done waited_ms=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|ms| ms.parse().ok())
        .unwrap_or_else(|| panic!("{log}"));
    assert!(
        waited <= 2600,
        "bounded from its arrival: {waited} ms: {log}"
    );
    assert!(log.contains("exit=done"), "{log}");
}

/// Slice 2C-3: the settings dialog shows the instances and their details read only, saved and
/// applied apart, and follows the keyboard, resizing, DPI changes and the state while it is shown
/// (its notices lost too), with one font at a time and no GDI object left; logical modality and
/// the quit as before.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_settings_dialog_shows_the_instances_read_only_and_follows_keyboard_resize_dpi_and_state() {
    let registry = Isolated::new("dialog-gui");
    let apps = Temp::new("dialog-gui-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 180);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "gui_operations_thread_started",
        "gui_both_running",
        "gui_file_edited_before_the_dialog",
        "gui_opens",
        "gui_every_control_is_made_with_one_font_of_its_own",
        "gui_list_keeps_the_settings_order_with_their_states",
        "gui_first_instance_selected_and_the_list_focused",
        "gui_saved_and_applied_settings_are_shown_apart",
        "gui_keyboard_selects_the_next_instance",
        "gui_tab_and_shift_tab_move_the_focus",
        "gui_keyboard_switches_the_page_and_the_selection_stays",
        "gui_operations_refused_while_it_is_shown",
        "gui_state_changes_reach_the_open_dialog",
        "gui_lost_update_notices_are_made_up_for_by_the_watch_timer",
        "gui_notices_for_another_generation_change_nothing",
        "gui_resize_lays_out_again_and_keeps_the_minimum",
        "gui_notes_are_whole_at_the_minimum_size",
        "gui_dpi_changes_keep_the_window_selection_page_and_one_font",
        "gui_dpi_changes_leave_no_gdi_object",
        "gui_enter_does_nothing",
        "gui_escape_closes_and_frees_its_font",
        "gui_reopens_new_and_closes_with_its_close_button",
        "gui_a_control_that_cannot_be_made_leaves_nothing",
        "gui_stock_font_fallback_is_never_deleted",
        "gui_open_and_close_leave_no_gdi_object",
        "gui_dialog_changes_no_file",
        "gui_shown_at_the_quit",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert_manifest_in_effect(&log);
    assert!(log.contains("common_controls=true"), "{log}");
    // The GDI counts the self-test measured (shown with `--nocapture`).
    for line in log.lines().filter(|line| {
        line.starts_with("selftest gdi_")
            || line.starts_with("selftest first_focus")
            || line.starts_with("selftest minimum")
    }) {
        eprintln!("{line}");
    }
    // The quit took the shown dialog with it, in order.
    assert!(log.contains("dialog_destroy reason=quit"), "{log}");
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed")
            && log.contains("exit=done"),
        "{log}"
    );
    assert!(log.contains("alive=0 peak=1"), "{log}");
    // What the self-test wrote before the dialog; nothing after it.
    let saved = settings::load(&app).unwrap();
    assert_eq!(saved.instances[0].description.as_deref(), Some("R&D notes"));
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_access_tab_confirms_and_runs_isolated_publication_actions() {
    let registry = Isolated::new("dialog-admin");
    let apps = Temp::new("dialog-admin-app");
    let app = app_with_two(&apps, false);
    let original = fs::read(settings::path(&app)).unwrap();
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for name in [
        "admin_gui_opens",
        "admin_gui_access_tab",
        "admin_gui_status_none",
        "admin_gui_confirmation_precedes_grant",
        "admin_gui_confirmation_note_does_not_overlap",
        "admin_gui_grant_and_status",
        "connect_token_is_hidden_until_explicitly_requested",
        "connect_token_can_be_copied_without_display",
        "connect_copy_failure_is_reported",
        "connect_token_copy_failure_is_reported",
        "connect_tab_departure_expires_a_pending_display",
        "connect_late_result_does_not_return_on_reopening_the_tab",
        "connect_regeneration_requires_a_visible_confirmation",
        "connect_regeneration_clears_old_token_and_restarts_only_after_success",
        "admin_gui_explicit_regrant",
        "admin_gui_revoke_without_stopping",
    ] {
        assert!(
            log.contains(&format!("selftest step={name} ok")),
            "{name}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    let fixture = "a".repeat(64);
    let requests = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    assert!(!log.contains(&fixture));
    assert!(!requests.contains(&fixture));
    assert!(!log.contains(&"b".repeat(64)) && !requests.contains(&"b".repeat(64)));
    assert_eq!(requests.matches("\"op\":\"read_token\"").count(), 6);
    assert_eq!(requests.matches("\"op\":\"regenerate_token\"").count(), 1);
    assert_eq!(fs::read(settings::path(&app)).unwrap(), original);
    assert!(!app.join(format!("stub-approved-{A}")).exists());
    assert!(!app.join(format!("stub-approved-{B}")).exists());

    // Use the existing isolated Access-tab process test for deletion as well.
    drop(run);
    let mut deletion = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-delete"],
        Some(&app),
    );
    require_icon(&deletion);
    let status = exit_within(&mut deletion, 90);
    let log = deletion.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for name in [
        "delete_unsaved_instance_rejected",
        "delete_dirty_draft_rejected_for_saved_instance",
        "delete_unfit_confirmation_refuses_direct_command",
        "delete_external_edit_refuses_stale_confirmation",
        "delete_failed_save_keeps_intent_and_exposes_retry",
        "delete_retry_converges_and_selects_the_remaining_instance",
        "delete_unknown_save_keeps_orphan_and_never_shows_success",
        "orphan_intent_requires_explicit_recovery_and_keeps_empty_settings",
    ] {
        assert!(
            log.contains(&format!("selftest step={name} ok")),
            "{name}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(settings::load(&app).unwrap().instances.is_empty());
    let disk = fs::read_to_string(app.join("tray-deletions.json")).unwrap();
    assert!(!disk.contains(A) && !disk.contains(B), "{disk}");
    let admin = fs::read_to_string(deletion._dir.0.join("admin.jsonl")).unwrap();
    let forget_count = |id| {
        admin
            .lines()
            .filter(|line| line.contains(id) && line.contains("\"op\":\"forget\""))
            .count()
    };
    assert_eq!(forget_count(A), 2, "{admin}");
    assert_eq!(forget_count(B), 2, "{admin}");
}

/// Review round 2 (R2-01, R2-04, R2-05, R2-06, and the Access actions while a save's result is not
/// known or the file cannot be used): every guard is reached through the product's handlers on the
/// UI thread, and the stand-in Native Host sees exactly one grant (the one carried out) and nothing
/// for the instance that left the saved settings.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_access_tab_guards_hold_at_the_handlers_on_the_ui_thread() {
    let registry = Isolated::new("dialog-admin-guards");
    let apps = Temp::new("dialog-admin-guards-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin-guards"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 150);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for name in [
        "admin_guards_b_left_the_settings_and_is_still_listed",
        "admin_guards_dialog_opens",
        "admin_guards_pages_turn_normally_on_the_ui_thread",
        "admin_guards_status_of_a",
        "admin_guards_removed_b_selected_actions_disabled",
        "admin_guards_removed_b_direct_commands_confirm_and_send_nothing",
        "admin_guards_back_to_a",
        "admin_guards_grant_confirmation_shown",
        "admin_guards_confirmation_locks_page_keys_tab_and_selection",
        "admin_guards_grant_unfit_click_refused",
        "admin_guards_grant_fits_after_resize",
        "admin_guards_stale_fit_is_measured_again_at_the_click",
        "admin_guards_grant_fits_again",
        "admin_guards_grant_unfit_again_click_refused",
        "admin_guards_back_leaves_the_unfit_confirmation",
        "admin_guards_revoke_confirmation_unfit_from_its_start",
        "admin_guards_revoke_unfit_click_refused_and_cancel_leaves_it",
        "admin_guards_unmeasured_confirmation_refused",
        "admin_guards_measured_again_it_fits_then_back",
        "admin_guards_pages_turn_again_after_the_confirmation",
        "admin_guards_dialog_reopened",
        "admin_guards_generation_2_grant_confirmed",
        "admin_guards_older_generation_event_keeps_the_newer_request",
        "admin_guards_duplicate_events_send_nothing_more_and_the_lock_ends",
        "admin_guards_save_unknown",
        "admin_guards_save_unknown_direct_commands_refused",
        "admin_guards_unusable_file_actions_disabled",
        "admin_guards_unusable_direct_commands_refused",
    ] {
        assert!(
            log.contains(&format!("selftest step={name} ok")),
            "{name}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    let record = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap_or_default();
    let count = |op: &str, id: &str| {
        record
            .lines()
            .filter(|line| line.contains(&format!("\"op\":\"{op}\"")) && line.contains(id))
            .count()
    };
    assert_eq!(count("grant", A), 1, "{record}");
    assert_eq!(count("revoke", A), 0, "{record}");
    assert!(
        !record.contains(B),
        "nothing for the removed instance: {record}"
    );
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn session_end_stops_servers_during_administration_and_deletion() {
    let registry = Isolated::new("dialog-admin-quit");
    let apps = Temp::new("dialog-admin-quit-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin-quit"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 15);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    assert!(
        log.contains("selftest step=admin_gui_request_running_at_quit ok"),
        "{log}"
    );
    assert!(log.contains("exit=done"), "{log}");
    assert!(log.contains("quit_supervisors count=2"), "{log}");
    assert!(log.contains("quit_done_via=session_end"), "{log}");
    let servers = server_pids(&run);
    assert_eq!(servers.len(), 2, "{log}");
    assert!(servers.into_iter().all(|pid| !alive(pid)), "{log}");
    let admin = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    let starts: Vec<_> = admin
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["event"] == "start")
        .collect();
    assert_eq!(starts.len(), 1, "{admin}");
    assert!(
        !alive(u32::try_from(starts[0]["pid"].as_u64().unwrap()).unwrap()),
        "{admin}"
    );
    drop(run);
    repeated_session_end_does_not_extend_the_deadline_during_deletion();
}

fn repeated_session_end_does_not_extend_the_deadline_during_deletion() {
    let scenario = "gui-delete-session-end";
    let registry = Isolated::new(scenario);
    let apps = Temp::new(scenario);
    let app = app_with_two(&apps, true);
    let before = fs::read(settings::path(&app)).unwrap();
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", scenario],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 30);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    assert!(
        log.contains("selftest step=delete_session_end_after_forget_before_save ok"),
        "{log}"
    );
    assert!(log.contains("quit_supervisors count=2"), "{log}");
    let elapsed = log
        .lines()
        .find_map(|line| {
            line.strip_prefix("quit_incomplete reason=session_end_deadline since_quit_ms=")
        })
        .and_then(|ms| ms.trim().parse::<u128>().ok())
        .unwrap_or_else(|| panic!("{log}"));
    assert!(
        elapsed < 2300,
        "the duplicate consumed part of the original budget: {log}"
    );
    assert_eq!(fs::read(settings::path(&app)).unwrap(), before);
    let intents: serde_json::Value =
        serde_json::from_slice(&fs::read(app.join("tray-deletions.json")).unwrap()).unwrap();
    assert_eq!(
        intents["pending"],
        serde_json::json!([{ "instance_id": A }])
    );
    assert!(
        server_pids(&run).into_iter().all(|pid| !alive(pid)),
        "{log}"
    );
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn controller_end_during_gui_admin_keeps_the_access_actions_disabled() {
    let registry = Isolated::new("dialog-admin-end");
    let apps = Temp::new("dialog-admin-end-app");
    let app = app_with_two(&apps, false);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin-end"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 20);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    assert!(
        log.contains("selftest step=admin_end_is_unknown_and_disabled ok"),
        "{log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=panicked"),
        "{log}"
    );
    assert!(!log.contains("FAIL"), "{log}");
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn controller_end_after_gui_grant_allows_close_and_accepts_one_late_answer() {
    admin_change_end("gui-admin-change-end", false);
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn controller_end_after_gui_revoke_allows_close_and_accepts_one_late_answer() {
    admin_change_end("gui-admin-revoke-end", true);
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_save_conflict_consumes_the_latest_pending_admin_status_request() {
    let registry = Isolated::new("dialog-admin-save-conflict");
    let apps = Temp::new("dialog-admin-save-conflict-app");
    let app = app_with_two(&apps, false);
    let mut run = tray(
        "serve",
        &registry,
        &[
            "--selftest",
            "--selftest-scenario",
            "gui-admin-save-conflict",
        ],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 35);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "admin_save_conflict_a_status_in_flight",
        "admin_save_conflict_b_selected_and_save_requested",
        "admin_save_conflict_external_revision_written",
        "admin_save_conflict_settled_then_latest_b_status_sent",
    ] {
        assert!(log.contains(&format!("selftest step={step} ok")), "{log}");
    }
    assert!(!log.contains("FAIL"), "{log}");
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_controller_end_clears_an_unsent_admin_confirmation() {
    let registry = Isolated::new("dialog-admin-confirm-end");
    let apps = Temp::new("dialog-admin-confirm-end-app");
    let app = app_with_two(&apps, false);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin-confirm-end"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 25);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    for step in [
        "admin_confirm_end_confirmation_shown_not_sent",
        "admin_confirm_end_confirmation_cleared_fail_closed",
        "admin_confirm_end_cancel_closes_without_mutation",
    ] {
        assert!(log.contains(&format!("selftest step={step} ok")), "{log}");
    }
    assert!(!log.contains("FAIL"), "{log}");
    let record = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    assert_eq!(
        record
            .lines()
            .filter(|line| line.contains("\"op\":\"grant\""))
            .count(),
        0
    );
    assert_eq!(
        record
            .lines()
            .filter(|line| line.contains("\"op\":\"revoke\""))
            .count(),
        0
    );
}

fn admin_change_end(scenario: &str, revoke: bool) {
    let registry = Isolated::new("dialog-admin-change-end");
    let apps = Temp::new("dialog-admin-change-end-app");
    let app = app_with_two(&apps, false);
    if revoke {
        let settings = settings::load(&app).unwrap();
        fs::write(
            app.join(format!("stub-approved-{}", settings.instances[0].id)),
            "1",
        )
        .unwrap();
    }
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", scenario],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 35);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    for name in [
        "admin_change_end_unknown_and_controller_ended",
        "admin_change_end_cancel_closes",
        "admin_change_end_reopened",
        "admin_change_end_unknown_survives_reopen_and_is_disabled",
        "admin_change_end_late_answer_updates_original_instance_only",
        "admin_change_end_duplicate_late_answer_rejected_controller_remains_ended",
    ] {
        assert!(log.contains(&format!("selftest step={name} ok")), "{log}");
    }
    assert!(!log.contains("FAIL"), "{log}");
    let record = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    let op = if revoke { "revoke" } else { "grant" };
    assert_eq!(
        record
            .lines()
            .filter(|line| line.contains(&format!("\"op\":\"{op}\"")))
            .count(),
        1,
        "{record}"
    );
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn unknown_gui_grant_is_not_retried_and_status_does_not_erase_its_result() {
    let registry = Isolated::new("dialog-admin-unknown");
    let apps = Temp::new("dialog-admin-unknown-app");
    let app = app_with_two(&apps, false);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui-admin-unknown"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 20);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    assert!(
        log.contains("selftest step=admin_gui_unknown_grant_and_current_status ok"),
        "{log}"
    );
    assert_eq!(
        fs::read_to_string(app.join(format!("stub-approved-{A}"))).unwrap(),
        "1"
    );
    let record = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    assert_eq!(
        record
            .lines()
            .filter(|line| line.contains("\"op\":\"grant\""))
            .count(),
        1,
        "{record}"
    );
}

/// Slice 2C-3: with no instance configured the dialog shows its empty state and no details.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_settings_dialog_with_no_instance_shows_its_empty_state() {
    let registry = Isolated::new("dialog-empty");
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "gui"],
        None,
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "gui_operations_thread_started",
        "gui_empty_dialog_opens",
        "gui_empty_state_is_shown_and_no_details",
        "gui_empty_dialog_closes_with_escape",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    for line in log
        .lines()
        .filter(|line| line.starts_with("selftest first_focus"))
    {
        eprintln!("{line}");
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert_manifest_in_effect(&log);
    assert!(log.contains("alive=0 peak=1"), "{log}");
}

/// The manifest's effect at run time is checked where it is embedded: an MSVC build (`build.rs`);
/// a GNU build embeds none and runs with the system's DPI and the classic controls.
fn assert_manifest_in_effect(log: &str) {
    if cfg!(target_env = "msvc") {
        assert!(
            log.contains(
                "selftest step=gui_manifest_in_effect_per_monitor_v2_and_common_controls_6 ok"
            ),
            "{log}"
        );
    }
}

/// Review round 1 (S2C3-04): the operations thread ends in order while the settings dialog is
/// shown: its end notice is handled, the dialog says the settings are not read any more, keeps the
/// last ones read, and goes on showing the servers' states. The quit is clean.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_open_dialog_shows_the_operations_thread_ending_in_order() {
    let registry = Isolated::new("controller-end");
    let apps = Temp::new("controller-end-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "controller-end"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 120);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "controller_started",
        "controller_instances_running",
        "controller_dialog_opens",
        "controller_dialog_shows_the_file_as_read",
        "controller_end_is_shown_in_the_open_dialog",
        "controller_end_was_drawn_by_its_notice_with_no_watch_timer",
        "controller_end_keeps_the_last_settings_read",
        "controller_end_leaves_the_servers_watched_and_shown",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    // Review round 2 (R2-02): no watch timer ran while the dialog was shown, so the notice alone
    // found the end and drew it; it is seen once, and never read again as "lost" (R2-03).
    assert!(
        !log.contains("operations_thread_end_seen via=watch_timer"),
        "{log}"
    );
    assert_eq!(
        log.matches("operations_thread_ended early=true exit=completed")
            .count(),
        1,
        "{log}"
    );
    assert!(!log.contains("exit=lost"), "{log}");
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed"),
        "{log}"
    );
}

/// Review round 1 (S2C3-04): it panics while the dialog is shown, and its end notice is lost: the
/// watch timer finds the end by itself, and the open dialog says so. The quit is incomplete (7),
/// as for any panic of the operations thread.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_open_dialog_shows_the_operations_thread_panicking_even_when_its_notice_is_lost() {
    let registry = Isolated::new("controller-panic");
    let apps = Temp::new("controller-panic-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "controller-panic"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 120);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    for step in [
        "controller_started",
        "controller_dialog_opens",
        "controller_dialog_shows_the_file_as_read",
        "controller_end_is_shown_in_the_open_dialog",
        "controller_end_notice_was_lost_and_found_by_the_watch_timer",
        "controller_end_keeps_the_last_settings_read",
        "controller_end_leaves_the_servers_watched_and_shown",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(
        log.contains("operations_thread_end_seen via=watch_timer"),
        "{log}"
    );
    assert_eq!(
        log.matches("operations_thread_ended early=true exit=panicked")
            .count(),
        1,
        "{log}"
    );
    assert!(!log.contains("exit=lost"), "{log}");
    assert!(log.contains("controller=panicked"), "{log}");
}

/// Slice 2C-4: the settings dialog edits a draft and saves it: kept apart from what is saved and
/// what runs, validated by the file's own rules, saved atomically through the operations thread,
/// refused when the file changed elsewhere, taken by the manager (a new instance not started, a
/// new target stopped and held), one save at a time; the file picker puts a path in the draft only.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_settings_dialog_edits_a_draft_and_saves_it_through_the_operations_thread() {
    let registry = Isolated::new("edit");
    let apps = Temp::new("edit-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "edit"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 240);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "edit_dialog_opens_with_a_clean_draft",
        "edit_typed_name_is_in_the_draft_and_marked_unsaved",
        "edit_draft_is_kept_across_instances_and_pages",
        "edit_runtime_updates_keep_the_typed_text_and_its_caret",
        "edit_dpi_changes_keep_the_draft",
        "edit_cancel_with_changes_warns_once_and_keeps_the_dialog",
        "edit_cancel_again_discards_and_writes_nothing",
        "edit_reopened_shows_the_saved_settings",
        "edit_invalid_port_is_refused_kept_and_focused",
        "edit_enter_saves_nothing",
        "edit_apply_saves_and_the_draft_is_clean_against_the_new_file",
        "edit_saved_port_reaches_the_manager_and_restarts_nothing",
        "edit_cancel_after_apply_closes_at_once_and_keeps_what_was_saved",
        "edit_add_puts_a_new_instance_in_the_draft_only",
        "edit_an_added_instance_can_be_taken_back",
        "edit_added_again_with_another_id",
        "edit_saving_without_a_target_is_refused",
        "edit_picker_cancelled_changes_nothing",
        "edit_picker_chooses_a_file_into_the_draft_only",
        "edit_added_instance_is_saved_and_reaches_the_manager_not_started",
        "edit_a_change_made_elsewhere_is_a_conflict_and_the_draft_stays",
        "edit_closed_after_the_conflict_writes_nothing",
        "edit_reloaded_outside_the_dialog",
        "edit_target_typed_stops_nothing_before_it_is_saved",
        "edit_target_saved_stops_and_holds_the_instance",
        "edit_check_box_is_in_the_draft",
        "edit_a_save_runs_alone_and_the_dialog_waits_for_it",
        "edit_cancel_and_escape_never_close_a_dialog_that_saves",
        "edit_the_waiting_save_completes_once",
        "edit_a_lost_save_request_is_found_by_the_watch_timer",
        "edit_ok_saves_then_closes",
        "edit_hosts_one_per_line_are_saved_as_a_list",
        "edit_the_logon_start_is_never_changed_by_a_save",
        "edit_shown_at_the_quit",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    // Each save the dialog asked for was handed on once, and only while nothing else was saving:
    // the three clicks made while one waited sent nothing more.
    let sent = log.matches("save_sent ").count();
    let done = log.matches("save_done ").count();
    assert_eq!(sent, done, "{log}");
    assert_eq!(sent, 8, "{log}");
    assert!(log.contains("save_asked_found via=watch_timer"), "{log}");
    assert!(log.contains("outcome=Conflict(Changed)"), "{log}");
    assert!(log.contains("dialog_close reason=saved"), "{log}");
    // The added instance was taken by the manager and never started; the target change held A.
    assert!(log.contains("settings_change=Added("), "{log}");
    assert!(
        log.contains(&format!("settings_change=TargetHeld(\"{A}\")")),
        "{log}"
    );
    assert!(
        log.contains("quit_done supervisor=stopped controller=completed"),
        "{log}"
    );
    assert!(log.contains("alive=0 peak=1"), "{log}");
}

/// Slice 2C-4: the tray's own quit, and the session's end, while the target's file picker (a
/// nested Windows loop) is open: the quit goes on, the dialog and its picker go with it, nothing is
/// written, and the tray ends in order within its bounds.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_quit_or_the_session_end_while_the_file_picker_is_open_ends_in_order() {
    for scenario in ["edit-picker-quit", "edit-picker-session-end"] {
        let registry = Isolated::new(scenario);
        let apps = Temp::new(&format!("{scenario}-app"));
        let app = app_with_two(&apps, true);
        let before = fs::read(settings::path(&app)).unwrap();
        let mut run = tray(
            "serve",
            &registry,
            &["--selftest", "--selftest-scenario", scenario],
            Some(&app),
        );
        require_icon(&run);
        let status = exit_within(&mut run, 60);
        let log = run.log();
        assert_eq!(status.code(), Some(0), "{scenario}: {log}");
        for step in [
            "edit_dialog_opens",
            "edit_picker_opens",
            "edit_a_second_browse_while_the_picker_is_open_is_refused",
            "edit_operations_refused_while_the_picker_is_open",
            "edit_quit_goes_on_with_the_picker_open",
        ] {
            assert!(
                log.contains(&format!("selftest step={step} ok")),
                "{scenario} {step}: {log}"
            );
        }
        // Review round 1 (P1): neither the dialog nor the tray's window was destroyed while the
        // picker was open (seen at their WM_DESTROY).
        assert!(
            log.contains("destroyed_during_picker=0"),
            "{scenario}: {log}"
        );
        assert!(!log.contains("FAIL"), "{scenario}: {log}");
        assert!(log.contains("exit=done"), "{scenario}: {log}");
        assert!(log.contains("alive=0 peak=1"), "{scenario}: {log}");
        assert_eq!(
            fs::read(settings::path(&app)).unwrap(),
            before,
            "{scenario}"
        );
        // The dialog is never destroyed under its picker: the picker is asked to close first, and
        // the dialog goes once it returned (before the quit's last step, or, when that step comes
        // first, with the tray's own window right after the picker returned).
        assert!(!log.contains("dialog_destroyed_at_finish"), "{log}");
        if scenario == "edit-picker-session-end" {
            // The session's end does not pump window messages: its last step finds the picker
            // still open, asks it to close, and leaves the dialog and the tray's window to go
            // after it.
            assert!(log.contains("session_end_done"), "{log}");
            assert!(log.contains("finish_waits_for_the_file_picker"), "{log}");
        }
        assert!(server_pids(&run).len() >= 2, "{scenario}: {log}");
    }
}

/// Slice 2C-4: the tray's own quit while a file picker is open that cannot be closed (as with a box
/// of its own the person must answer first): the quit goes on, and its bound ends the tray as an
/// incomplete quit (7) instead of waiting for the person. Nothing is written.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_file_picker_that_cannot_be_closed_never_holds_the_quit_beyond_its_bound() {
    // (scenario, the bound in ms from the quit's beginning: a normal quit's picker wait, or the
    // session's end's own `SESSION_END_WAIT`; review round 1, S2C4-07)
    for (scenario, bound) in [
        ("edit-picker-stuck", 5_000u128),
        ("edit-picker-stuck-session-end", 2_500),
    ] {
        let registry = Isolated::new(scenario);
        let apps = Temp::new(&format!("{scenario}-app"));
        let app = app_with_two(&apps, true);
        let before = fs::read(settings::path(&app)).unwrap();
        let mut run = tray(
            "serve",
            &registry,
            &["--selftest", "--selftest-scenario", scenario],
            Some(&app),
        );
        require_icon(&run);
        let status = exit_within(&mut run, 60);
        let log = run.log();
        assert_eq!(status.code(), Some(7), "{scenario}: {log}");
        for step in [
            "edit_dialog_opens",
            "edit_picker_opens",
            "edit_a_second_browse_while_the_picker_is_open_is_refused",
            "edit_operations_refused_while_the_picker_is_open",
            "edit_quit_goes_on_with_a_picker_that_cannot_close",
        ] {
            assert!(
                log.contains(&format!("selftest step={step} ok")),
                "{scenario} {step}: {log}"
            );
        }
        assert!(!log.contains("FAIL"), "{scenario}: {log}");
        assert!(log.contains("finish_waits_for_the_file_picker"), "{log}");
        let since = log
            .lines()
            .find_map(|line| {
                line.strip_prefix("quit_incomplete reason=file_picker_open since_quit_ms=")
            })
            .and_then(|ms| ms.trim().parse::<u128>().ok())
            .unwrap_or_else(|| panic!("{scenario}: {log}"));
        // Within the bound, give or take the 250 ms tick and a busy machine; never a new 5 s on
        // top of the session's 2.5 s.
        eprintln!("{scenario}: ended {since} ms after the quit began (bound {bound} ms)");
        assert!(since <= bound + 900, "{scenario}: {since} ms: {log}");
        assert!(!log.contains("dialog_destroyed_at_finish"), "{log}");
        assert!(
            log.contains("destroyed_during_picker=0"),
            "{scenario}: {log}"
        );
        assert_eq!(fs::read(settings::path(&app)).unwrap(), before);
    }
}

/// Review round 1 (S2C4-04, path B): a save is written and its result is not known, the operations
/// thread alive. The controller says the file is not known; the manager starts nothing on what it
/// had (a restart, a crash's restart, a start, Start All), while what runs keeps running on its old
/// target; the dialog keeps the draft and saves nothing; a reload ends it, holding the new target.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_save_whose_result_is_not_known_fails_closed_until_a_reload() {
    let registry = Isolated::new("edit-save-unknown");
    let apps = Temp::new("edit-save-unknown-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "edit-save-unknown"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 120);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for step in [
        "edit_b_stopped_before",
        "edit_dialog_opens",
        "edit_save_written_but_not_known_with_the_thread_alive",
        "edit_path_b_fails_closed",
        "edit_nothing_starts_while_the_save_is_not_known",
        "edit_a_reload_ends_it_and_the_saved_target_is_held",
        "edit_saving_works_again_after_the_reload",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(
        log.contains("settings_error=settings_save_unknown"),
        "{log}"
    );
    assert!(log.contains("refused=SettingsUnusable"), "{log}");
    assert!(
        log.contains(&format!("settings_change=TargetHeld(\"{A}\")")),
        "{log}"
    );
}

/// Slice 2C-4: the operations thread ends after it wrote a save and before it reported it: the
/// dialog says the result is not known (never "not saved", never "saved"), keeps the draft, and can
/// save nothing more. The quit is incomplete (7), as for any panic of the thread.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_save_whose_result_is_lost_with_the_operations_thread_is_not_known() {
    let registry = Isolated::new("edit-save-panic");
    let apps = Temp::new("edit-save-panic-app");
    let app = app_with_two(&apps, true);
    let mut run = tray(
        "serve",
        &registry,
        &["--selftest", "--selftest-scenario", "edit-save-panic"],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(7), "{log}");
    for step in [
        "edit_dialog_opens",
        "edit_description_typed",
        "edit_save_whose_result_is_lost_is_said_to_be_not_known",
        "edit_nothing_can_be_saved_once_the_thread_ended",
        "edit_path_a_fails_closed",
    ] {
        assert!(
            log.contains(&format!("selftest step={step} ok")),
            "{step}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(
        log.contains("outcome=Unknown reason=controller_ended"),
        "{log}"
    );
    // Review round 1 (S2C4-04, path A): nothing starts on the settings the manager had.
    assert!(
        log.contains("settings_error=settings_save_unknown reason=save_result_lost"),
        "{log}"
    );
    assert!(log.contains("refused=SettingsUnusable"), "{log}");
    assert!(log.contains("controller=panicked"), "{log}");
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_test_run_never_registers_the_logon_entry_by_itself() {
    // Default autostart is "on", and there is no settings file: still nothing is registered, because
    // this is not a normal product start (isolated registry, stand-in server, isolated app dir).
    let real_before = real_run_value();
    let registry = Isolated::new("noregister");
    let mut run = tray("serve", &registry, &["--run-seconds", "3"], None);
    require_icon(&run);
    assert_eq!(run.child.0.wait().unwrap().code(), Some(0), "{}", run.log());
    assert_eq!(
        registry.registry.run_value().unwrap(),
        None,
        "nothing registered in the isolated key"
    );
    assert!(
        !settings::path(&run.app).exists(),
        "and no settings file was written"
    );
    assert_eq!(real_run_value(), real_before);
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn only_the_instances_whose_server_autostart_is_on_start_with_the_tray() {
    let registry = Isolated::new("serverauto");
    // B is off in the file: the tray runs, A starts, B does not.
    let off = Temp::new("off");
    let app = app_with_two(&off, false);
    let mut run = tray("serve", &registry, &["--run-seconds", "3"], Some(&app));
    require_icon(&run);
    assert_eq!(run.child.0.wait().unwrap().code(), Some(0), "{}", run.log());
    assert_eq!(started_instances(&run), [A], "{}", run.log());
    assert!(
        !run.log().contains(&format!("state=Starting instance={B}")),
        "{}",
        run.log()
    );
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn an_invalid_settings_file_shows_an_error_and_starts_nothing_and_is_not_overwritten() {
    let registry = Isolated::new("invalid");
    let dir = Temp::new("invalidapp");
    let app = dir.0.join("app");
    fs::create_dir_all(&app).unwrap();
    for (text, code) in [
        ("{\"version\":3}", "settings_unknown_version"),
        (
            r#"{"version":1,"autostart":true,"server_autostart":true,"listen_port":8765,"allow_hosts":[],"vault_mode":"follow_active","pinned_vault_path":null}"#,
            "settings_v1_needs_update",
        ),
    ] {
        fs::write(settings::path(&app), text).unwrap();
        let mut run = tray("serve", &registry, &["--run-seconds", "3"], Some(&app));
        require_icon(&run);
        assert_eq!(run.child.0.wait().unwrap().code(), Some(0), "{}", run.log());
        let log = run.log();
        assert!(log.contains(&format!("settings_error={code}")), "{log}");
        assert!(
            log.contains("icon=Error"),
            "the icon shows the error: {log}"
        );
        assert!(server_pids(&run).is_empty());
        assert_eq!(fs::read_to_string(settings::path(&app)).unwrap(), text);
    }
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_taken_port_and_a_refusing_vault_are_shown_as_errors_and_not_retried() {
    for (mode, expected) in [
        ("port-in-use", "PortInUse"),
        ("refuse-vault", "VaultRefused"),
    ] {
        let registry = Isolated::new(mode);
        let apps = Temp::new(mode);
        let app = app_with_two(&apps, false);
        let mut run = tray(mode, &registry, &["--run-seconds", "4"], Some(&app));
        require_icon(&run);
        assert_eq!(run.child.0.wait().unwrap().code(), Some(0), "{}", run.log());
        let log = run.log();
        assert!(log.contains(&format!("state=Error({expected}")), "{log}");
        assert!(log.contains("icon=Error"), "{log}");
        assert_eq!(server_pids(&run).len(), 1, "not retried: {log}");
        // After the error the retry is offered (Start is enabled); a stop is not, and neither is a
        // restart, which is only for a server that runs (review round 1, F-09).
        assert!(
            log.lines().any(|l| l.starts_with("view_instance")
                && l.contains(A)
                && l.contains("start=true stop=false restart=false")),
            "{log}"
        );
    }
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn killing_the_tray_leaves_no_server_behind_in_ui_mode_too() {
    let registry = Isolated::new("kill");
    let apps = Temp::new("kill-app");
    let app = app_with_two(&apps, true);
    let mut run = tray("hang", &registry, &[], Some(&app));
    require_icon(&run);
    wait_until("both servers to run", || {
        run.log().contains(&format!("state=Running instance={A}"))
            && run.log().contains(&format!("state=Running instance={B}"))
    });
    let servers = server_pids(&run);
    assert_eq!(servers.len(), 2);
    assert!(servers.iter().all(|pid| alive(*pid)));
    run.child.0.kill().unwrap();
    let _ = run.child.0.wait();
    for server in servers {
        wait_until("the job object to end every server", || !alive(server));
    }
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_second_tray_for_the_same_application_directory_is_refused() {
    let registry = Isolated::new("twice");
    let first = tray("serve", &registry, &["--run-seconds", "6"], None);
    require_icon(&first);
    let mut second = tray(
        "serve",
        &registry,
        &["--run-seconds", "1"],
        Some(&first.app),
    );
    assert_eq!(
        second.child.0.wait().unwrap().code(),
        Some(3),
        "{}",
        second.log()
    );
    assert!(second.log().contains("exit=already_running"));
    assert!(server_pids(&second).is_empty());
    let mut first = first;
    assert_eq!(first.child.0.wait().unwrap().code(), Some(0));
}

// ---- The auto-start registration on a real (isolated) registry ----

fn exe() -> PathBuf {
    PathBuf::from(r"C:\Users\ユーザー\My Apps\Memocampus\memocampus-tray.exe")
}

#[test]
fn registering_and_unregistering_touches_only_the_tray_value() {
    let isolated = Isolated::new("registry");
    let registry = &isolated.registry;
    registry.put_other("Alpha", "\"C:\\a\\a.exe\"").unwrap();
    registry.put_other("Beta", "\"C:\\b b\\b.exe\" /x").unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::NotRegistered
    );

    // Off while it is off: nothing happens, no error.
    assert_eq!(
        autostart::disable(registry, &exe()).unwrap(),
        Autostart::NotRegistered
    );
    // On, twice: one value, the quoted path (spaces and non-ASCII letters intact).
    assert_eq!(
        autostart::enable(registry, &exe()).unwrap(),
        Autostart::Registered(Approval::Enabled)
    );
    assert_eq!(
        autostart::enable(registry, &exe()).unwrap(),
        Autostart::Registered(Approval::Enabled)
    );
    assert_eq!(
        registry.run_value().unwrap().as_deref(),
        Some("\"C:\\Users\\ユーザー\\My Apps\\Memocampus\\memocampus-tray.exe\"")
    );
    // The other applications' entries are exactly as they were.
    assert_eq!(
        registry.other("Alpha").unwrap().as_deref(),
        Some("\"C:\\a\\a.exe\"")
    );
    assert_eq!(
        registry.other("Beta").unwrap().as_deref(),
        Some("\"C:\\b b\\b.exe\" /x")
    );
    assert_eq!(
        autostart::disable(registry, &exe()).unwrap(),
        Autostart::NotRegistered
    );
    assert_eq!(registry.run_value().unwrap(), None);
    assert_eq!(
        registry.other("Alpha").unwrap().as_deref(),
        Some("\"C:\\a\\a.exe\"")
    );
    assert_eq!(
        registry.other("Beta").unwrap().as_deref(),
        Some("\"C:\\b b\\b.exe\" /x")
    );
}

#[test]
fn a_moved_executable_and_a_windows_side_choice_are_detected_and_respected() {
    let isolated = Isolated::new("moved");
    let registry = &isolated.registry;
    autostart::enable(
        registry,
        &PathBuf::from(r"D:\old place\memocampus-tray.exe"),
    )
    .unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::PathMismatch(Approval::Enabled)
    );
    // Looking did not rewrite it.
    assert_eq!(
        registry.run_value().unwrap().as_deref(),
        Some("\"D:\\old place\\memocampus-tray.exe\"")
    );

    // The user turned it off in Windows' startup management: a record in StartupApproved.
    let disabled = [3u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    registry.put_approved(&disabled).unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::PathMismatch(Approval::DisabledByWindows)
    );
    // Enabling again (the user asked) registers the path, and still does not override Windows' record.
    assert_eq!(
        autostart::enable(registry, &exe()).unwrap(),
        Autostart::Registered(Approval::DisabledByWindows)
    );
    assert_eq!(
        registry.approved_bytes().unwrap().as_deref(),
        Some(&disabled[..])
    );
    // An enabled record reads as enabled; one in a shape not known reads as unknown, and is left alone.
    registry
        .put_approved(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::Registered(Approval::Enabled)
    );
    registry.put_approved(&[9, 9]).unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::Registered(Approval::Unknown)
    );
    assert_eq!(
        registry.approved_bytes().unwrap().as_deref(),
        Some(&[9u8, 9][..])
    );
}

#[test]
fn the_isolated_registry_cannot_be_pointed_at_the_real_keys_and_cleans_up_after_itself() {
    for bad in ["", "a b", "..\\x", "a\\b", &"x".repeat(100)] {
        assert!(WinRegistry::isolated(bad).is_err(), "{bad:?}");
    }
    assert!(
        WinRegistry::user().remove_isolated().is_err(),
        "never removes the real key"
    );
    let id = unique("cleanup");
    let registry = WinRegistry::isolated(&id).unwrap();
    autostart::enable(&registry, &exe()).unwrap();
    assert!(registry.run_value().unwrap().is_some());
    registry.remove_isolated().unwrap();
    assert_eq!(
        registry.run_value().unwrap(),
        None,
        "the private keys are gone"
    );
    assert_eq!(registry.approved_bytes().unwrap(), None);
    assert_eq!(VALUE_NAME, "MemocampusTray");
}

/// Review round 1: a self-test scenario is a verification option of `--selftest` only, and an
/// unknown one is a bad command line; neither starts anything.
#[test]
fn a_selftest_scenario_needs_the_selftest_and_must_be_known() {
    let dir = Temp::new("scenario");
    for args in [
        &["--selftest-scenario", "start"][..],
        &["--selftest", "--selftest-scenario", "anything"],
        &["--selftest", "--selftest-scenario"],
    ] {
        let log = dir.0.join("tray.log");
        let status = Command::new(TRAY)
            .args(args)
            .arg("--log")
            .arg(&log)
            .env("MEMOCAMPUS_APP_DIR", dir.0.join("app"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(2), "{args:?}");
        assert!(!dir.0.join("app").exists(), "{args:?}: nothing was started");
    }
}

// ---- UAT-06-B2: the UI event diagnostics are an observation only ----

/// They observe the settings dialog: with `--headless` there is none, and the run is refused as a
/// bad command line (never started with them silently off), before anything else.
#[test]
fn the_ui_event_diagnostics_with_headless_are_a_bad_command_line() {
    let dir = Temp::new("diag-headless");
    let log = dir.0.join("tray.log");
    let status = Command::new(TRAY)
        .args([
            "--headless",
            "--diagnostic-ui-events",
            "--registry-root",
            "unused",
        ])
        .arg("--log")
        .arg(&log)
        .env("MEMOCAMPUS_APP_DIR", dir.0.join("app"))
        .env("LOCALAPPDATA", dir.0.join("localappdata"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
    assert!(!dir.0.join("app").exists(), "nothing was started");
}

/// B2-03 and B2-02: an isolated Access-tab run with the diagnostics does exactly what it does
/// without them (the same steps, the same requests, its settings untouched, its isolated registry),
/// and its log is complete evidence holding fixed words and numbers only.
#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn the_ui_event_diagnostics_change_nothing_the_access_tab_does_and_their_log_is_complete() {
    let registry = Isolated::new("dialog-diag");
    let apps = Temp::new("dialog-diag-app");
    let app = app_with_two(&apps, false);
    let original = fs::read(settings::path(&app)).unwrap();
    let mut run = tray(
        "serve",
        &registry,
        &[
            "--selftest",
            "--selftest-scenario",
            "gui-admin",
            "--diagnostic-ui-events",
        ],
        Some(&app),
    );
    require_icon(&run);
    let status = exit_within(&mut run, 90);
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    for name in [
        "admin_gui_opens",
        "admin_gui_access_tab",
        "admin_gui_status_none",
        "admin_gui_confirmation_precedes_grant",
        "admin_gui_confirmation_note_does_not_overlap",
        "admin_gui_grant_and_status",
        "admin_gui_explicit_regrant",
        "admin_gui_revoke_without_stopping",
    ] {
        assert!(
            log.contains(&format!("selftest step={name} ok")),
            "{name}: {log}"
        );
    }
    assert!(!log.contains("FAIL"), "{log}");
    assert!(log.contains("diagnostic_ui_events started=true"), "{log}");
    assert!(
        log.contains("diagnostic_ui_events end=complete drained=true stopped=false recorded=true"),
        "{log}"
    );
    assert_eq!(fs::read(settings::path(&app)).unwrap(), original);
    let requests = fs::read_to_string(run._dir.0.join("admin.jsonl")).unwrap();
    assert_eq!(requests.matches("\"op\":\"read_token\"").count(), 6);
    assert_eq!(requests.matches("\"op\":\"regenerate_token\"").count(), 1);

    let files: Vec<_> = fs::read_dir(app.join("logs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("ui-events-") && name.ends_with(".jsonl")
        })
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let events = fs::read_to_string(&files[0]).unwrap();
    let result = fs::read_to_string(memocampus_tray::diag::result_path(&files[0])).ok();
    assert!(result.is_some(), "the session's result file");
    let audit = memocampus_tray::diag::audit(&events, result.as_deref());
    assert_eq!(audit.verdict, "complete", "{audit:?}");
    let coverage = memocampus_tray::diag::coverage(&events, 1);
    assert!(coverage.ok, "{coverage:?}");
    for kind in [
        "session_start",
        "watch_summary",
        "command_begin",
        "admin_button_decision",
        "op_enqueue",
        "admin_result_received",
    ] {
        assert!(events.contains(&format!("\"kind\":\"{kind}\"")), "{kind}");
    }
    // A grant handed over carries its request's id (the correlation id), never its content.
    assert!(events.contains("\"op\":\"admin_grant\""));
    // Nothing of the run's own: no path, no instance id, no token, no URL.
    for banned in [
        app.to_string_lossy().as_ref(),
        "\\\\",
        A,
        B,
        &"a".repeat(64),
        &"b".repeat(64),
        "http",
    ] {
        assert!(!events.contains(banned), "{banned}");
    }
}

// ---- S2-01: no verification run can write the user's real Run key ----

#[test]
fn a_selftest_without_an_isolated_registry_is_refused_before_any_registry_access() {
    let real_before = real_run_value();
    let dir = Temp::new("refused");
    let log = dir.0.join("tray.log");
    let status = Command::new(TRAY)
        .arg("--selftest")
        .arg("--log")
        .arg(&log)
        .env("MEMOCAMPUS_APP_DIR", dir.0.join("app"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
    let text = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("exit=selftest_needs_isolated_registry"),
        "{text}"
    );
    assert!(!text.contains("tray_icon=created"), "it never got going");
    assert!(
        !dir.0.join("app").exists(),
        "no application directory, no settings: it stopped first"
    );
    assert_eq!(real_run_value(), real_before);
}

#[test]
fn the_real_run_key_cannot_be_written_through_any_handle_a_verification_run_gets() {
    use memocampus_tray::mode::{decide, Flags, RunMode};
    let real_before = real_run_value();
    // A verification option without an isolated registry: the real key, read-only.
    let flags = Flags {
        run_seconds: true,
        ..Flags::default()
    };
    let mode = decide(&flags).unwrap();
    assert_eq!(mode, RunMode::ReadOnly);
    let registry = WinRegistry::for_mode(&mode).unwrap();
    assert!(!registry.is_writable());
    // Every write path refuses, in the registry layer, before it touches anything.
    let denied = |result: std::io::Result<()>| {
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        )
    };
    denied(registry.set_run_value("\"C:\\x\\x.exe\""));
    denied(registry.delete_run_value());
    denied(autostart::enable(&registry, &exe()).map(|_| ()));
    denied(autostart::disable(&registry, &exe()).map(|_| ()));
    // Reading is allowed.
    assert_eq!(registry.run_value().unwrap(), real_before);
    // The plain accessor used by these tests to look at the real key is read-only too.
    assert!(!WinRegistry::user().is_writable());
    // Only the product mode gets a writable real handle (not written to here), and an isolated id a
    // private writable one.
    assert!(WinRegistry::for_mode(&RunMode::Product)
        .unwrap()
        .is_writable());
    let isolated = Isolated::new("mode");
    let private = WinRegistry::for_mode(&RunMode::Isolated(isolated.id.clone())).unwrap();
    assert!(private.is_writable() && private.is_isolated());
    assert_eq!(real_run_value(), real_before, "the real key did not change");
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn a_verification_run_without_an_isolated_registry_registers_nothing() {
    // `--run-seconds` and a stand-in server, no `--registry-root`, an isolated application
    // directory with no settings file: the first-run registration must not happen.
    let real_before = real_run_value();
    let dir = Temp::new("readonly");
    let app = dir.0.join("app");
    fs::create_dir_all(&app).unwrap();
    let log = dir.0.join("tray.log");
    let mut child = Reaped(
        Command::new(TRAY)
            .arg("--log")
            .arg(&log)
            .args(["--run-seconds", "3", "--mcp-exe"])
            .arg(stub())
            .env("MEMOCAMPUS_APP_DIR", &app)
            .env("LOCALAPPDATA", dir.0.join("localappdata"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let code = child.0.wait().unwrap().code();
    let text = fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(real_run_value(), real_before, "the real Run key changed");
    assert!(!settings::path(&app).exists(), "no first-run settings file");
}

// ---- S2-07: only a known StartupApproved record is interpreted ----

#[test]
fn a_startup_record_of_an_unknown_type_or_shape_is_unknown_and_left_alone() {
    let isolated = Isolated::new("approved");
    let registry = &isolated.registry;
    autostart::enable(registry, &exe()).unwrap();
    // Right type and length, an enabled first byte: enabled. A disabled one: disabled.
    registry
        .put_approved(&[6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::Registered(Approval::Enabled)
    );
    registry
        .put_approved(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8])
        .unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::Registered(Approval::DisabledByWindows)
    );
    // A first byte nobody documented, a longer record, a flag in a reserved byte: unknown.
    for record in [
        &[1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..],
        &[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..],
        &[3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..],
    ] {
        registry.put_approved(record).unwrap();
        assert_eq!(
            autostart::status(registry, &exe()),
            Autostart::Registered(Approval::Unknown),
            "{record:?}"
        );
        assert_eq!(
            registry.approved_bytes().unwrap().as_deref(),
            Some(record),
            "left as Windows wrote it"
        );
    }
    // The right bytes in the wrong registry type (a string): not a record this build knows.
    registry.put_approved_text("\u{3}").unwrap();
    assert_eq!(
        autostart::status(registry, &exe()),
        Autostart::Registered(Approval::Unknown)
    );
}

// ---- S2-06 / S2-08: closing the window is the orderly quit ----

struct Search {
    pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn visit(window: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: `lparam` is the `Search` the caller passed and keeps alive for the whole call.
    let search = unsafe { &mut *(lparam as *mut Search) };
    let mut owner = 0u32;
    // SAFETY: plain queries about a window handle.
    unsafe { GetWindowThreadProcessId(window, &mut owner) };
    if owner != search.pid {
        return 1;
    }
    let mut name = [0u16; 64];
    // SAFETY: the buffer is 64 wide characters, as passed.
    let length = unsafe { GetClassNameW(window, name.as_mut_ptr(), 64) } as usize;
    if String::from_utf16_lossy(&name[..length]) == "MemocampusTrayHost" {
        search.found = Some(window);
        return 0;
    }
    1
}

fn tray_window(pid: u32) -> HWND {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let mut search = Search { pid, found: None };
        // SAFETY: the callback only reads and writes the `Search` it is given.
        unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
        if let Some(window) = search.found {
            return window;
        }
        assert!(Instant::now() < until, "the tray's window was not found");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[cfg_attr(
    feature = "no-desktop",
    ignore = "needs a desktop with a notification area"
)]
fn wm_close_is_the_orderly_quit_and_asking_twice_is_harmless() {
    let registry = Isolated::new("wmclose");
    let apps = Temp::new("wmclose-app");
    let app = app_with_two(&apps, true);
    let mut run = tray("serve", &registry, &[], Some(&app));
    require_icon(&run);
    wait_until("both servers to run", || {
        run.log().contains(&format!("state=Running instance={A}"))
            && run.log().contains(&format!("state=Running instance={B}"))
    });
    let pids = server_pids(&run);
    assert!(!pids.is_empty());
    let window = tray_window(run.child.0.id());
    // Two close requests back to back: the second arrives while the first quit is under way.
    // SAFETY: messages posted to the tray's own window, in a process this test started.
    unsafe {
        PostMessageW(window, WM_CLOSE, 0, 0);
        PostMessageW(window, WM_CLOSE, 0, 0);
    }
    let until = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = run.child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < until,
            "the tray did not exit after WM_CLOSE: {}",
            run.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let log = run.log();
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(log.matches("quit_begin").count(), 1, "one quit: {log}");
    assert_eq!(
        log.matches("quit_done supervisor=stopped controller=completed")
            .count(),
        1,
        "{log}"
    );
    assert!(
        log.contains("exit=done") && !log.contains("quit_incomplete"),
        "{log}"
    );
    // The window was not destroyed before the quit (the server was stopped through the quit).
    assert!(
        log.find("quit_begin").unwrap() < log.find("quit_done").unwrap(),
        "{log}"
    );
    for pid in pids {
        wait_until("the stand-in server to be gone", || !alive(pid));
    }
}
