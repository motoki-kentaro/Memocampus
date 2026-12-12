//! `memocampus-tray.exe`: the Windows tray application (Issue #67). A GUI-subsystem program: no
//! console window, ever. It shows the tray icon and menu, starts the Streamable HTTP server of
//! `memocampus-mcp.exe` (the one beside it) for each instance of `tray-settings.json` whose
//! `server_autostart` is on, and registers itself for logon through the per-user Run key when the user
//! asks (or, once, on the very first normal start).
//!
//!   memocampus-tray.exe                      the tray (what the Run key starts)
//!
//! Options for verification only; none is needed or used in normal operation:
//!
//!   --log <file>         append state changes and actions to a file
//!   --run-seconds <n>    quit by itself after n seconds
//!   --mcp-exe <path>     another server executable (a stand-in); --mcp-arg <arg> adds an argument
//!   --registry-root <id> use a private copy of the Run key under HKCU\Software\MemocampusTrayTest
//!   --selftest           run a scripted sequence through the same actions as the menu, then quit
//!   --selftest-scenario <name>
//!                        with --selftest only: which scripted sequence (standard, start,
//!                        operations, menu, unresponsive, close-while-busy, session-end-while-busy,
//!                        gui, controller-end, controller-panic, edit, edit-picker-quit,
//!                        edit-picker-session-end, edit-picker-stuck, edit-save-panic)
//!   --headless           Slice 1's host: no icon, no menu, no registration (`--no-autostart`
//!                        does not start the server)
//!
//! An observation option, not a verification one (it changes neither the mode nor anything the
//! tray does):
//!
//!   --diagnostic-ui-events
//!                        record the settings dialog's input, notifications, layout, watch timer
//!                        and operations queue to `<app dir>\logs\ui-events-*.jsonl` (`diag`:
//!                        fixed words and numbers only, no text of any field, no key typed). Not
//!                        with `--headless` (no dialog to observe: a bad command line). A start
//!                        that fails is told in a message box; the tray runs on without it.
//!
//! Which registry a run may write is decided once, before anything touches it (`mode`): only a start
//! with none of the options above and no `MEMOCAMPUS_APP_DIR` is the product, with the user's real
//! Run key and the first-run registration (settings file absent, so the default "start at logon"
//! applies). With `--registry-root` the run gets a private copy of the keys. Any other verification
//! option leaves the real Run key readable and **unwritable**: no registration, toggle, update or
//! removal can reach it. `--selftest` drives toggles, so it is refused (exit 2) without
//! `--registry-root`.
//!
//! Exit codes: 0 done, 2 bad command line, 3 another tray runs for this application directory,
//! 4 no usable application directory, 5 no tray icon could be created, 6 a self-test step failed,
//! 7 the quit did not finish cleanly (a server's stop was not confirmed in time), in the tray and in
//! the headless host alike.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    std::process::exit(host::run());
}

#[cfg(windows)]
mod host {
    use memocampus_tray::autostart::WinRegistry;
    use memocampus_tray::instance::{self, InstanceError};
    use memocampus_tray::manager::{finish_all, Incarnation, InstanceManager, Spawner};
    use memocampus_tray::mode::{self, Flags, RunMode};
    use memocampus_tray::settings;
    use memocampus_tray::state::{RestartPolicy, ServerState, Snapshot};
    use memocampus_tray::supervisor::{SpecSource, Supervisor, Timings};
    use memocampus_tray::ui::{self, snapshot_line, Scenario, UiConfig, EXIT_QUIT_INCOMPLETE};
    use memocampus_tray::winproc::WinLauncher;
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::mpsc::{self, Sender};
    use std::time::{Duration, Instant};

    /// The headless host's supervisors: the real launcher, reports to the main loop.
    struct HeadlessSpawner {
        exe: PathBuf,
        extra_args: Vec<OsString>,
        reports: Sender<(String, Incarnation, Snapshot)>,
    }

    impl Spawner for HeadlessSpawner {
        fn spawn(&mut self, id: &str, incarnation: Incarnation, source: SpecSource) -> Supervisor {
            let mut launcher = WinLauncher::new(self.exe.clone());
            launcher.extra_args = self.extra_args.clone();
            let (reports, owner) = (self.reports.clone(), id.to_owned());
            Supervisor::spawn(
                Box::new(launcher),
                source,
                Timings::standard(),
                RestartPolicy::standard(),
                Box::new(move |snapshot| {
                    let _ = reports.send((owner.clone(), incarnation, snapshot.clone()));
                }),
            )
        }
    }

    struct Args {
        run_seconds: Option<u64>,
        log: Option<PathBuf>,
        autostart: bool,
        mcp_exe: Option<PathBuf>,
        mcp_args: Vec<OsString>,
        headless: bool,
        registry_root: Option<String>,
        selftest: bool,
        scenario: Option<Scenario>,
        diagnostic_ui_events: bool,
    }

    fn parse() -> Option<Args> {
        let mut args = Args {
            run_seconds: None,
            log: None,
            autostart: true,
            mcp_exe: None,
            mcp_args: Vec::new(),
            headless: false,
            registry_root: None,
            selftest: false,
            scenario: None,
            diagnostic_ui_events: false,
        };
        let mut it = std::env::args_os().skip(1);
        while let Some(name) = it.next() {
            match name.to_str()? {
                "--run-seconds" => args.run_seconds = Some(it.next()?.to_str()?.parse().ok()?),
                "--log" => args.log = Some(PathBuf::from(it.next()?)),
                "--no-autostart" => args.autostart = false,
                "--mcp-exe" => args.mcp_exe = Some(PathBuf::from(it.next()?)),
                "--mcp-arg" => args.mcp_args.push(it.next()?),
                "--headless" => args.headless = true,
                "--selftest" => args.selftest = true,
                memocampus_tray::diag::FLAG => args.diagnostic_ui_events = true,
                "--registry-root" => args.registry_root = Some(it.next()?.to_str()?.to_owned()),
                "--selftest-scenario" => {
                    args.scenario = Some(Scenario::parse(it.next()?.to_str()?)?)
                }
                _ => return None,
            }
        }
        // A scenario is a self-test's: on its own it is a bad command line.
        if args.scenario.is_some() && !args.selftest {
            return None;
        }
        // The UI event diagnostics observe the settings dialog: the headless host has none, and
        // they are never left silently off (UAT-06-B2, B2-03).
        if args.diagnostic_ui_events && args.headless {
            return None;
        }
        Some(args)
    }

    /// The tray: icon, menu, message loop. The single-instance guard lives as long as it runs.
    fn run_ui(
        args: &Args,
        mode: &RunMode,
        app_dir: PathBuf,
        _instance: instance::SingleInstance,
    ) -> i32 {
        // The registry this run may use follows from its mode alone.
        let registry = match WinRegistry::for_mode(mode) {
            Ok(registry) => registry,
            Err(_) => return 2,
        };
        let mcp_exe = args.mcp_exe.clone().unwrap_or_else(default_mcp_exe);
        let product = mode.first_run_registration();
        ui::run(UiConfig {
            app_dir,
            mcp_exe,
            mcp_args: args.mcp_args.clone(),
            registry,
            product,
            log: args.log.clone(),
            run_seconds: args.run_seconds,
            selftest: args.selftest,
            scenario: args.scenario.unwrap_or(Scenario::Standard),
        })
    }

    /// The server executable: beside this one, as installed.
    fn default_mcp_exe() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|me| me.parent().map(|dir| dir.join("memocampus-mcp.exe")))
            .unwrap_or_else(|| PathBuf::from("memocampus-mcp.exe"))
    }

    pub fn run() -> i32 {
        let Some(args) = parse() else { return 2 };
        let log = args.log.clone();
        // Before anything else, and before any registry access: which registry this run may write.
        let mode = match mode::decide(&Flags {
            registry_root: args.registry_root.clone(),
            selftest: args.selftest,
            run_seconds: args.run_seconds.is_some(),
            log: args.log.is_some(),
            mcp_exe: args.mcp_exe.is_some(),
            mcp_args: !args.mcp_args.is_empty(),
            no_autostart: !args.autostart,
            headless: args.headless,
            app_dir_override: std::env::var_os("MEMOCAMPUS_APP_DIR").is_some(),
        }) {
            Ok(mode) => mode,
            Err(_) => {
                if let Some(path) = &log {
                    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                        let _ = writeln!(file, "exit=selftest_needs_isolated_registry");
                    }
                }
                return 2;
            }
        };
        let write_line = move |text: String| {
            if let Some(path) = &log {
                if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = file.write_all(format!("{text}\n").as_bytes());
                }
            }
        };
        let Some(app_dir) = settings::app_dir() else {
            write_line("exit=no_app_dir".into());
            return 4;
        };
        let _instance = match instance::acquire(&app_dir) {
            Ok(instance) => instance,
            Err(InstanceError::AlreadyRunning) => {
                write_line("exit=already_running".into());
                return 3;
            }
            Err(InstanceError::Failed) => {
                write_line("exit=instance_failed".into());
                return 3;
            }
        };

        if !args.headless {
            // UAT-06-B2: an observation only. The mode above was decided without it; whether it
            // starts or not, the tray runs the same.
            if args.diagnostic_ui_events {
                match memocampus_tray::diag::start(&app_dir) {
                    Ok(_) => write_line("diagnostic_ui_events started=true".into()),
                    Err(error) => {
                        write_line(format!(
                            "diagnostic_ui_events started=false reason={}",
                            error.word()
                        ));
                        memocampus_tray::diag::tell_start_failed(error);
                    }
                }
            }
            let code = run_ui(&args, &mode, app_dir, _instance);
            // The session's end: no more events, everything queued written, then its end record;
            // waited for a moment at most (nothing when off).
            // Its result is the session's result file (Product mode has no `--log`), and here.
            if let Some(end) = memocampus_tray::diag::finish(memocampus_tray::diag::FINISH_WAIT) {
                write_line(format!(
                    "diagnostic_ui_events end={} drained={} stopped={} recorded={}",
                    end.end.word(),
                    end.drained,
                    end.stopped,
                    end.recorded
                ));
            }
            return code;
        }

        // The server executable: beside this one, as installed, unless a test says otherwise.
        let exe = args.mcp_exe.clone().unwrap_or_else(default_mcp_exe);
        let (reports, received) = mpsc::channel();
        let mut manager = InstanceManager::new(
            Box::new(HeadlessSpawner {
                exe,
                extra_args: args.mcp_args.clone(),
                reports,
            }),
            &app_dir,
        );
        if manager.deletions_unavailable() {
            write_line("deletion_intents_unavailable".into());
        }
        match settings::load(&app_dir) {
            Ok(settings) => {
                for change in manager.apply(&settings) {
                    write_line(format!("settings_change={change:?}"));
                }
                if args.autostart {
                    let started = manager.autostart();
                    write_line(format!("autostart instances={}", started.len()));
                }
            }
            // Nothing is started on guessed values, and the file is left as it is.
            Err(error) => {
                manager.load_failed(&error.code());
                write_line(format!("settings_error={}", error.code()));
            }
        }
        let until = args
            .run_seconds
            .map(|seconds| Instant::now() + Duration::from_secs(seconds));
        let deliver = |manager: &mut InstanceManager, wait: Duration| {
            if let Ok((id, incarnation, snapshot)) = received.recv_timeout(wait) {
                write_line(snapshot_line(&id, &snapshot));
                manager.on_snapshot(&id, incarnation, snapshot);
            }
        };
        while until.is_none_or(|until| Instant::now() < until) {
            deliver(&mut manager, Duration::from_millis(100));
        }
        // Every supervisor stops its server at once; they are waited for together.
        let supervisors = manager.begin_quit();
        let all_ended = finish_all(supervisors, Instant::now() + Duration::from_secs(15));
        while let Ok(()) = received.try_recv().map(|(id, incarnation, snapshot)| {
            write_line(snapshot_line(&id, &snapshot));
            manager.on_snapshot(&id, incarnation, snapshot);
        }) {}
        let states: Vec<ServerState> = manager
            .statuses()
            .into_iter()
            .map(|status| status.snapshot.state)
            .collect();
        let last = states
            .iter()
            .find(|state| **state != ServerState::Stopped)
            .cloned()
            .unwrap_or(ServerState::Stopped);
        write_line(format!(
            "exit={} final={last:?}",
            if all_ended { "done" } else { "incomplete" }
        ));
        // The same code as the tray's for a quit that did not finish cleanly.
        if all_ended {
            0
        } else {
            EXIT_QUIT_INCOMPLETE
        }
    }
}
