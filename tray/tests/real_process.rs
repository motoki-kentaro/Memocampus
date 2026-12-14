//! The supervisor against real processes on Windows: a stand-in server (`examples/stub_mcp.rs`)
//! that prints the real server's stderr lines and honours the same management channel. The real
//! `memocampus-mcp` is exercised against the same channel in `mcp-server/tests/http_mcp.rs`.
//!
//! Isolated: every test uses its own temporary application directory and process; nothing here
//! reads or changes the user's Memocampus data, settings or any server already running.
#![cfg(windows)]

use memocampus_tray::settings::{self, Instance, Settings};
use memocampus_tray::state::{
    ErrorKind, LastExit, LaunchId, RestartPolicy, RunningGeneration, ServerState, Snapshot,
    VaultStatus,
};
use memocampus_tray::supervisor::{
    Command, Discard, Finish, LaunchSource, LaunchSpec, Prepared, Supervisor, Timings,
};
use memocampus_tray::winproc::WinLauncher;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};

const TRAY: &str = env!("CARGO_BIN_EXE_memocampus-tray");

fn stub() -> PathBuf {
    // `cargo test` builds the examples beside the binaries: target/<profile>/examples. The tray
    // binary's own location is the reliable anchor (a test binary may sit in a build directory).
    let exe = Path::new(TRAY)
        .parent()
        .unwrap()
        .join("examples")
        .join("stub_mcp.exe");
    assert!(exe.is_file(), "build the example first: {}", exe.display());
    exe
}

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "memocampus-tray-it-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
                ^ std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
/// Kills and reaps a process the test started, even when the test panics first.
struct Reaped(Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
    let until = Instant::now() + Duration::from_secs(15);
    while !condition() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `pid=<n> console_window=<b> console_processes=<n>` lines the stub appended, one per start.
fn starts(file: &Path) -> Vec<(u32, String)> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let pid = line
                .split_whitespace()
                .next()?
                .strip_prefix("pid=")?
                .parse()
                .ok()?;
            Some((pid, line.to_owned()))
        })
        .collect()
}

struct Rig {
    supervisor: Supervisor,
    info: PathBuf,
    _dir: Temp,
}

fn timings() -> Timings {
    Timings {
        start_timeout: Duration::from_millis(1500),
        stop_timeout: Duration::from_millis(1500),
        kill_wait: Duration::from_secs(3),
        poll: Duration::from_millis(20),
    }
}

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

/// One instance of the settings (the stand-in reads only its port, and records the rest).
fn instance(id: &str, name: &str, vault: &Path, port: u16) -> Instance {
    Instance {
        id: id.into(),
        name: name.into(),
        description: None,
        vault_path: vault.to_string_lossy().into_owned(),
        listen_port: port,
        allow_hosts: Vec::new(),
        server_autostart: true,
    }
}

fn spec() -> LaunchSpec {
    LaunchSpec {
        args: instance(A, "Personal", Path::new(r"C:\Vaults\p.sqlite3"), 8765).server_args(),
    }
}

/// A version 2 settings file with these instances.
fn write_settings(app: &Path, instances: Vec<Instance>) {
    settings::save(
        app,
        &Settings {
            instances,
            ..Settings::default()
        },
    )
    .unwrap();
}

fn rig(mode: &str, policy: RestartPolicy) -> Rig {
    let dir = Temp::new(mode);
    let info = dir.file("starts.txt");
    let mut launcher = WinLauncher::new(stub());
    launcher.extra_args = vec![
        "--stub".into(),
        mode.into(),
        "--stub-pid-file".into(),
        info.clone().into(),
    ];
    let supervisor = Supervisor::spawn(
        Box::new(launcher),
        Box::new(|| Ok(spec())),
        timings(),
        policy,
        Box::new(|_| {}),
    );
    Rig {
        supervisor,
        info,
        _dir: dir,
    }
}

fn wait_state(rig: &Rig, what: &str, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let mut last = rig.supervisor.snapshot();
    wait_until(what, || {
        last = rig.supervisor.snapshot();
        condition(&last)
    });
    last
}

fn once() -> RestartPolicy {
    RestartPolicy::new(0, Duration::from_secs(60), vec![Duration::from_millis(20)])
}

#[test]
fn a_started_server_has_no_console_and_stops_over_the_management_pipe() {
    let rig = rig("serve", once());
    rig.supervisor.send(Command::Start);
    let up = wait_state(&rig, "running", |s| s.state == ServerState::Running);
    assert_eq!(up.vault, VaultStatus::Unknown);
    assert!(up.port.is_some());
    let launches = starts(&rig.info);
    assert_eq!(launches.len(), 1);
    let (pid, line) = &launches[0];
    assert_eq!(up.pid, Some(*pid));
    // No console window and no console at all: there is nothing to show.
    assert!(
        line.contains("console_window=false console_processes=0"),
        "{line}"
    );
    assert!(alive(*pid));

    rig.supervisor.send(Command::Stop);
    let stopped = wait_state(&rig, "stopped", |s| s.state == ServerState::Stopped);
    // It left by the stop request: exit 0, no termination.
    assert_eq!(stopped.last_exit, Some(LastExit::Graceful));
    wait_until("the process to be gone", || !alive(*pid));
}

#[test]
fn restart_and_the_restart_after_a_crash_start_silent_servers_too() {
    let rig = rig(
        "serve",
        RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(20)]),
    );
    rig.supervisor.send(Command::Start);
    wait_state(&rig, "running", |s| s.state == ServerState::Running);
    rig.supervisor.send(Command::Restart);
    wait_until("a second start", || starts(&rig.info).len() == 2);
    wait_state(&rig, "running again", |s| {
        s.state == ServerState::Running && s.pid == Some(starts(&rig.info)[1].0)
    });
    let launches = starts(&rig.info);
    assert_ne!(launches[0].0, launches[1].0);
    wait_until("the first to be gone", || !alive(launches[0].0));
    for (_, line) in &launches {
        assert!(
            line.contains("console_window=false console_processes=0"),
            "{line}"
        );
    }
}

#[test]
fn a_crash_is_seen_from_the_exit_code_and_a_refusal_from_its_code() {
    let crash = rig("crash", once());
    crash.supervisor.send(Command::Start);
    let end = wait_state(&crash, "the crash", |s| {
        matches!(s.state, ServerState::Error(_))
    });
    assert_eq!(end.state, ServerState::Error(ErrorKind::CrashLoop));
    assert_eq!(end.last_exit, Some(LastExit::Code(101)));
    assert_eq!(end.pid, None);

    let vault = rig("refuse-vault", once());
    vault.supervisor.send(Command::Start);
    let end = wait_state(&vault, "the refusal", |s| {
        matches!(s.state, ServerState::Error(_))
    });
    assert_eq!(
        end.state,
        ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into()))
    );
    assert_eq!(
        end.vault,
        VaultStatus::Refused("vault_publication_pending".into())
    );
    assert_eq!(end.restarts, 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&vault.info).len(), 1, "a refusal is not retried");

    let port = rig("port-in-use", once());
    port.supervisor.send(Command::Start);
    let end = wait_state(&port, "the refusal", |s| {
        matches!(s.state, ServerState::Error(_))
    });
    assert_eq!(end.state, ServerState::Error(ErrorKind::PortInUse));
}

#[test]
fn a_server_that_ignores_the_stop_is_terminated_and_only_that_one() {
    let bystander_info = Temp::new("bystander");
    let info = bystander_info.file("starts.txt");
    let mut bystander = Reaped(
        Process::new(stub())
            .args(["--stub", "idle", "--stub-pid-file"])
            .arg(&info)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let bystander_pid = bystander.0.id();

    let rig = rig("hang", once());
    rig.supervisor.send(Command::Start);
    wait_state(&rig, "running", |s| s.state == ServerState::Running);
    let pid = starts(&rig.info)[0].0;
    let began = Instant::now();
    rig.supervisor.send(Command::Stop);
    let stopped = wait_state(&rig, "stopped", |s| s.state == ServerState::Stopped);
    assert!(
        began.elapsed() >= Duration::from_millis(1400),
        "it waited for the timeout first"
    );
    assert_eq!(stopped.last_exit, Some(LastExit::Forced));
    wait_until("the hung server to be gone", || !alive(pid));
    // The same kind of process, started by someone else, is untouched.
    assert!(alive(bystander_pid), "an unrelated server was stopped");
    drop(rig);
    assert!(alive(bystander_pid));
    bystander.0.kill().unwrap();
}

#[test]
fn a_server_that_never_listens_is_an_error_and_is_ended() {
    let rig = rig("silent", once());
    rig.supervisor.send(Command::Start);
    let end = wait_state(&rig, "the timeout", |s| {
        matches!(s.state, ServerState::Error(_))
    });
    assert_eq!(end.state, ServerState::Error(ErrorKind::StartTimeout));
    let pid = starts(&rig.info)[0].0;
    wait_until("it to be gone", || !alive(pid));
}

/// Review round 1, F-01/F-04: the real launcher creates the process suspended. A start withdrawn
/// at the commit (the instance was held, stopped or the tray quits in that moment) ends it before
/// the server ran at all: the stand-in, which records its start first thing, never records it.
#[test]
fn a_start_withdrawn_at_the_commit_never_lets_the_real_server_run() {
    struct Withdrawn;
    impl LaunchSource for Withdrawn {
        fn prepare(&mut self) -> Result<Prepared, Discard> {
            Ok(Prepared {
                spec: spec(),
                ticket: 0,
            })
        }
        fn commit(
            &mut self,
            _ticket: u64,
            _resume: &mut dyn FnMut() -> Result<(), Discard>,
        ) -> Result<LaunchId, Discard> {
            Err(Discard::Refused(ErrorKind::Held(
                "instance_target_changed".into(),
            )))
        }
    }
    let dir = Temp::new("withdrawn");
    let info = dir.file("starts.txt");
    let mut launcher = WinLauncher::new(stub());
    launcher.extra_args = vec![
        "--stub".into(),
        "serve".into(),
        "--stub-pid-file".into(),
        info.clone().into(),
    ];
    let supervisor = Supervisor::spawn(
        Box::new(launcher),
        Box::new(Withdrawn),
        timings(),
        once(),
        Box::new(|_| {}),
    );
    supervisor.send(Command::Start);
    wait_until("the refusal", || {
        supervisor.snapshot().state
            == ServerState::Error(ErrorKind::Held("instance_target_changed".into()))
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(starts(&info).is_empty(), "the server never ran");
    assert_eq!(supervisor.snapshot().pid, None);
}

#[test]
fn a_missing_executable_is_reported_and_nothing_starts() {
    let supervisor = Supervisor::spawn(
        Box::new(WinLauncher::new(PathBuf::from(
            "C:\\definitely\\not\\here\\memocampus-mcp.exe",
        ))),
        Box::new(|| Ok(spec())),
        timings(),
        once(),
        Box::new(|_| {}),
    );
    supervisor.send(Command::Start);
    wait_until("the error", || {
        supervisor.snapshot().state == ServerState::Error(ErrorKind::McpMissing)
    });
}

/// Starts the tray program with its own isolated application directory.
struct TrayProcess {
    child: Reaped,
    log: PathBuf,
    info: PathBuf,
    app: PathBuf,
    _dir: Temp,
}

fn tray(extra: &[&str], app: Option<&Path>) -> TrayProcess {
    tray_mode("serve", extra, app)
}

fn tray_mode(mode: &str, extra: &[&str], app: Option<&Path>) -> TrayProcess {
    let dir = Temp::new("tray");
    let app_dir = app
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.file("app"));
    if app.is_none() {
        // A new application directory: one instance, starting with the tray.
        fs::create_dir_all(&app_dir).unwrap();
        write_settings(
            &app_dir,
            vec![instance(A, "Personal", &dir.file("p.sqlite3"), 8765)],
        );
    }
    let (log, info) = (dir.file("tray.log"), dir.file("starts.txt"));
    let child = Process::new(TRAY)
        // Slice 1's host: no icon, no menu, no logon registration. (Slice 2 made the tray the default.)
        .arg("--headless")
        .arg("--log")
        .arg(&log)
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
        .arg(&info)
        .args(extra)
        .env("MEMOCAMPUS_APP_DIR", &app_dir)
        .env("LOCALAPPDATA", dir.file("localappdata"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    TrayProcess {
        child: Reaped(child),
        log,
        info,
        app: app_dir,
        _dir: dir,
    }
}

#[test]
fn persisted_deletion_intent_is_applied_before_first_autostart_after_tray_restart() {
    let dir = Temp::new("deletion-autostart");
    let app = &dir.0;
    write_settings(
        app,
        vec![
            instance(A, "Pending", &dir.file("a.sqlite3"), 8765),
            instance(B, "Other", &dir.file("b.sqlite3"), 8766),
        ],
    );
    let intent = format!(r#"{{"version":1,"pending":[{{"instance_id":"{A}"}}]}}"#);
    let intent_path = dir.file("tray-deletions.json");
    fs::write(&intent_path, &intent).unwrap();
    let mut first = tray(&[], Some(app));
    wait_until("unaffected instance to run", || {
        fs::read_to_string(&first.log)
            .unwrap_or_default()
            .contains(&format!("state=Running instance={B}"))
    });
    let first_starts = starts_by_instance(&first.info);
    first.child.0.kill().unwrap();
    first.child.0.wait().unwrap();
    for (pid, _, _) in first_starts {
        wait_until("Job Object to end the child", || !alive(pid));
    }
    let mut restarted = tray(&["--run-seconds", "2"], Some(app));
    assert_eq!(restarted.child.0.wait().unwrap().code(), Some(0));
    let launched = starts_by_instance(&restarted.info);
    assert_eq!(
        launched
            .iter()
            .map(|(_, id, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec![B],
        "startup allowed the persisted deletion target or blocked the unaffected instance",
    );
    assert_eq!(fs::read_to_string(intent_path).unwrap(), intent);
}

#[test]
fn invalid_deletion_intent_file_blocks_all_first_autostart_and_allows_quit() {
    let dir = Temp::new("deletion-unavailable");
    let app = &dir.0;
    write_settings(
        app,
        vec![
            instance(A, "First", &dir.file("a.sqlite3"), 8765),
            instance(B, "Second", &dir.file("b.sqlite3"), 8766),
        ],
    );
    let intent_path = dir.file("tray-deletions.json");
    fs::write(&intent_path, b"{").unwrap();
    let mut run = tray(&["--run-seconds", "1"], Some(app));
    assert_eq!(run.child.0.wait().unwrap().code(), Some(0));
    assert!(
        starts(&run.info).is_empty(),
        "unavailable deletion file allowed an automatic start"
    );
    let log = fs::read_to_string(&run.log).unwrap();
    assert!(log.contains("deletion_intents_unavailable"), "{log}");
    assert!(log.contains("autostart instances=0"), "{log}");
    assert!(log.contains("exit=done final=Stopped"), "{log}");
    assert_eq!(fs::read(intent_path).unwrap(), b"{");
}

#[test]
fn killing_the_tray_does_not_leave_the_server_behind() {
    let mut tray = tray(&[], None);
    wait_until("the server to run", || {
        fs::read_to_string(&tray.log)
            .unwrap_or_default()
            .contains("state=Running")
    });
    let server = starts(&tray.info)[0].0;
    assert!(alive(server));
    // As a crash or a Task Manager "End task" would: no chance to run any cleanup.
    tray.child.0.kill().unwrap();
    let _ = tray.child.0.wait();
    wait_until("the orphan guard to end the server", || !alive(server));
}

#[test]
fn the_job_object_alone_ends_a_server_that_ignores_both_the_stop_and_the_pipe_closing() {
    // `hang` prints that it listens, then ignores a stop request and ignores the management pipe
    // closing. Nothing but the job object can end it when the tray is killed: this separates the
    // orphan guard from the graceful path (where the server also leaves on its own when the pipe closes).
    let mut tray = tray_mode("hang", &[], None);
    wait_until("the server to run", || {
        fs::read_to_string(&tray.log)
            .unwrap_or_default()
            .contains("state=Running")
    });
    let server = starts(&tray.info)[0].0;
    assert!(alive(server));
    tray.child.0.kill().unwrap();
    let _ = tray.child.0.wait();
    wait_until("the job object to end the server", || !alive(server));
}

#[test]
fn a_quit_stops_the_server_gracefully_and_a_second_tray_is_refused() {
    let first = tray(&["--run-seconds", "4"], None);
    let mut first = first;
    wait_until("the server to run", || {
        fs::read_to_string(&first.log)
            .unwrap_or_default()
            .contains("state=Running")
    });
    let server = starts(&first.info)[0].0;

    // The same application directory: refused, and the first is not disturbed.
    let mut second = tray(&["--run-seconds", "1"], Some(&first.app));
    let second_status = second.child.0.wait().unwrap();
    assert_eq!(
        second_status.code(),
        Some(3),
        "{}",
        fs::read_to_string(&second.log).unwrap_or_default()
    );
    assert!(fs::read_to_string(&second.log)
        .unwrap()
        .contains("exit=already_running"));
    assert!(
        starts(&second.info).is_empty(),
        "the refused tray started no server"
    );
    assert!(alive(server));

    // Another application directory: allowed at the same time.
    let mut other = tray(&["--run-seconds", "1"], None);
    wait_until("the other server to run", || {
        fs::read_to_string(&other.log)
            .unwrap_or_default()
            .contains("state=Running")
    });
    assert_eq!(other.child.0.wait().unwrap().code(), Some(0));

    // The first ends by its own timer: a graceful stop, then exit 0.
    assert_eq!(first.child.0.wait().unwrap().code(), Some(0));
    let log = fs::read_to_string(&first.log).unwrap();
    assert!(log.contains("last_exit=Some(Graceful)"), "{log}");
    assert!(log.contains("exit=done final=Stopped"), "{log}");
    wait_until("the server to be gone", || !alive(server));
}

#[test]
fn an_invalid_settings_file_starts_nothing() {
    let dir = Temp::new("badsettings");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    for (text, code) in [
        ("{\"version\":3}", "settings_unknown_version"),
        // Version 2 with a field missing: one bad instance makes the whole file unusable.
        (
            "{\"version\":2,\"autostart\":true,\"instances\":[{\"id\":\"x\"}]}",
            "settings_invalid_fields",
        ),
    ] {
        fs::write(settings::path(&app), text).unwrap();
        let mut tray = tray(&["--run-seconds", "1"], Some(&app));
        assert_eq!(tray.child.0.wait().unwrap().code(), Some(0));
        let log = fs::read_to_string(&tray.log).unwrap();
        assert!(log.contains(code), "{log}");
        assert!(
            starts(&tray.info).is_empty(),
            "no server on a guessed value"
        );
        // The file is untouched.
        assert_eq!(fs::read_to_string(settings::path(&app)).unwrap(), text);
    }
}

/// What the stand-in recorded at each start: `(pid, instance, the whole line)`.
fn starts_by_instance(file: &Path) -> Vec<(u32, String, String)> {
    starts(file)
        .into_iter()
        .map(|(pid, line)| {
            let instance = line
                .split_whitespace()
                .find_map(|word| word.strip_prefix("instance="))
                .unwrap_or_default()
                .to_owned();
            (pid, instance, line)
        })
        .collect()
}

#[test]
fn each_configured_instance_runs_its_own_server_with_its_own_arguments() {
    let dir = Temp::new("two");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    // A target with a space and Japanese letters: it must reach the server as one argument.
    let personal = dir.file("My Vaults").join("個人 personal.sqlite3");
    let work = dir.file("w.sqlite3");
    let mut work_instance = instance(B, "仕事 Work", &work, 8766);
    work_instance.description = Some("Work browsing".into());
    work_instance.allow_hosts = vec!["a.example.net:8443".into()];
    write_settings(
        &app,
        vec![instance(A, "Personal", &personal, 8765), work_instance],
    );
    let mut tray = tray(&["--run-seconds", "4"], Some(&app));
    wait_until("both servers to run", || {
        let log = fs::read_to_string(&tray.log).unwrap_or_default();
        log.contains(&format!("state=Running instance={A}"))
            && log.contains(&format!("state=Running instance={B}"))
    });
    let launches = starts_by_instance(&tray.info);
    assert_eq!(launches.len(), 2, "{launches:?}");
    for (id, vault, port) in [(A, &personal, "8765"), (B, &work, "8766")] {
        let (pid, _, line) = launches.iter().find(|(_, owner, _)| owner == id).unwrap();
        assert!(alive(*pid));
        assert!(
            line.contains(&format!("vault={:?}", vault.to_string_lossy())),
            "{line}"
        );
        assert!(line.contains(&format!("\"127.0.0.1:{port}\"")), "{line}");
        assert!(line.contains("\"--name\""), "{line}");
        assert!(
            !line.to_lowercase().contains("token"),
            "no token on the command line: {line}"
        );
        assert!(
            line.contains("console_window=false console_processes=0"),
            "{line}"
        );
    }
    let work_line = &launches.iter().find(|(_, owner, _)| owner == B).unwrap().2;
    assert!(work_line.contains("\"仕事 Work\""), "{work_line}");
    assert!(work_line.contains("\"Work browsing\""), "{work_line}");
    assert!(work_line.contains("\"a.example.net:8443\""), "{work_line}");
    // The quit stops both, gracefully.
    assert_eq!(tray.child.0.wait().unwrap().code(), Some(0));
    let log = fs::read_to_string(&tray.log).unwrap();
    for id in [A, B] {
        assert!(
            log.contains(&format!("state=Stopped instance={id} pid=None port=None vault=Unknown restarts=0 last_exit=Some(Graceful)")),
            "{log}"
        );
    }
    assert!(log.contains("exit=done final=Stopped"), "{log}");
    for (pid, _, _) in launches {
        wait_until("the servers to be gone", || !alive(pid));
    }
}

#[test]
fn a_crash_loop_or_a_refusal_of_one_instance_leaves_the_other_running() {
    let dir = Temp::new("independent");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    let c = "16fd2706-8baf-433b-82eb-8c7fada847da";
    write_settings(
        &app,
        vec![
            instance(A, "Crashing", &dir.file("a.sqlite3"), 9101),
            instance(B, "Fine", &dir.file("b.sqlite3"), 9102),
            instance(c, "Refused", &dir.file("c.sqlite3"), 9103),
        ],
    );
    let mode_a = format!("{A}=crash");
    let mode_c = format!("{c}=refuse-vault");
    let mut tray = tray(
        &[
            "--run-seconds",
            "12",
            "--mcp-arg",
            "--stub-mode-for",
            "--mcp-arg",
            &mode_a,
            "--mcp-arg",
            "--stub-mode-for",
            "--mcp-arg",
            &mode_c,
        ],
        Some(&app),
    );
    wait_until("A to give up, C refused, B running", || {
        let log = fs::read_to_string(&tray.log).unwrap_or_default();
        log.contains(&format!("state=Error(CrashLoop) instance={A}"))
            && log.contains(&format!(
                "state=Error(VaultRefused(\"vault_publication_pending\")) instance={c}"
            ))
            && log.contains(&format!("state=Running instance={B}"))
    });
    let launches = starts_by_instance(&tray.info);
    let count = |id: &str| launches.iter().filter(|(_, owner, _)| owner == id).count();
    // A: the first start and its three restarts (the standard policy). C: never retried. B: once.
    assert_eq!(count(A), 4, "{launches:?}");
    assert_eq!(count(c), 1, "{launches:?}");
    assert_eq!(count(B), 1, "{launches:?}");
    let b = launches.iter().find(|(_, owner, _)| owner == B).unwrap().0;
    assert!(alive(b), "B was not touched");
    tray.child.0.kill().unwrap();
    let _ = tray.child.0.wait();
    wait_until("the job object to end B", || !alive(b));
}

#[test]
fn a_version_1_file_starts_nothing_and_is_left_as_it_is() {
    let dir = Temp::new("legacy");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    let v1 = r#"{"version":1,"autostart":true,"server_autostart":true,"listen_port":8765,"allow_hosts":[],"vault_mode":"follow_active","pinned_vault_path":null}"#;
    fs::write(settings::path(&app), v1).unwrap();
    let mut tray = tray(&["--run-seconds", "1"], Some(&app));
    assert_eq!(tray.child.0.wait().unwrap().code(), Some(0));
    let log = fs::read_to_string(&tray.log).unwrap();
    assert!(
        log.contains("settings_error=settings_v1_needs_update"),
        "{log}"
    );
    assert!(
        starts(&tray.info).is_empty(),
        "no server, no active vault followed"
    );
    assert_eq!(fs::read_to_string(settings::path(&app)).unwrap(), v1);
    // Nothing else was made: no approval, no token, no instance directory.
    let names: Vec<String> = fs::read_dir(&app)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "logs")
        .collect();
    assert_eq!(names, [settings::FILE_NAME], "{names:?}");
}

#[test]
fn no_instance_configured_starts_nothing() {
    let dir = Temp::new("empty");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    write_settings(&app, Vec::new());
    let mut run = tray(&["--run-seconds", "1"], Some(&app));
    assert_eq!(run.child.0.wait().unwrap().code(), Some(0));
    assert!(starts(&run.info).is_empty());
    // And no settings file at all: the same, and none is written by the headless host.
    let bare = dir.file("bare");
    fs::create_dir_all(&bare).unwrap();
    let mut run = tray(&["--run-seconds", "1"], Some(&bare));
    assert_eq!(run.child.0.wait().unwrap().code(), Some(0));
    assert!(starts(&run.info).is_empty());
    assert!(!settings::path(&bare).exists());
}

#[test]
fn the_quit_stops_hanging_servers_side_by_side_not_one_after_another() {
    // Three servers that ignore the stop request: each is ended only after the supervisor's stop
    // timeout (8 s in the product). One after another that would be 24 s and more; side by side it
    // is one timeout.
    let dir = Temp::new("parallel");
    let app = dir.file("app");
    fs::create_dir_all(&app).unwrap();
    let c = "16fd2706-8baf-433b-82eb-8c7fada847da";
    write_settings(
        &app,
        vec![
            instance(A, "One", &dir.file("a.sqlite3"), 9201),
            instance(B, "Two", &dir.file("b.sqlite3"), 9202),
            instance(c, "Three", &dir.file("c.sqlite3"), 9203),
        ],
    );
    let mut tray = tray_mode("hang", &["--run-seconds", "3"], Some(&app));
    wait_until("three servers to run", || {
        starts(&tray.info).len() == 3
            && [A, B, c].iter().all(|id| {
                fs::read_to_string(&tray.log)
                    .unwrap_or_default()
                    .contains(&format!("state=Running instance={id}"))
            })
    });
    let began = Instant::now();
    let status = tray.child.0.wait().unwrap();
    let took = began.elapsed();
    assert_eq!(status.code(), Some(0));
    assert!(
        took < Duration::from_secs(16),
        "the stops ran side by side: {took:?}"
    );
    let log = fs::read_to_string(&tray.log).unwrap();
    // Each one was ended by force after its stop timeout (a supervisor's last report, when it ends,
    // repeats its final state, so a line may appear twice).
    for id in [A, B, c] {
        assert!(
            log.lines().any(|line| line.starts_with("state=Stopped")
                && line.contains(&format!("instance={id}"))
                && line.contains("last_exit=Some(Forced)")),
            "{id}: {log}"
        );
    }
    for (pid, _) in starts(&tray.info) {
        wait_until("the hung servers to be gone", || !alive(pid));
    }
}

// ---- Issue #105, Slice 2C-6B: the generation notice over each child's own pipe ----

/// A source that names every start it commits with a new number, as the instance manager does.
struct Numbered(u64);

impl LaunchSource for Numbered {
    fn prepare(&mut self) -> Result<Prepared, Discard> {
        Ok(Prepared {
            spec: spec(),
            ticket: 0,
        })
    }
    fn commit(
        &mut self,
        _ticket: u64,
        resume: &mut dyn FnMut() -> Result<(), Discard>,
    ) -> Result<LaunchId, Discard> {
        resume()?;
        self.0 += 1;
        Ok(LaunchId {
            incarnation: 9,
            number: self.0,
        })
    }
}

/// A supervisor of the stand-in in `mode` whose notice does `notice`, with numbered starts.
fn notice_rig(mode: &str, notice: &str) -> Rig {
    notice_rig_timed(mode, notice, timings())
}

/// As `notice_rig`, with these timings (the notice is awaited for `start_timeout`).
fn notice_rig_timed(mode: &str, notice: &str, timings: Timings) -> Rig {
    let dir = Temp::new(&format!("notice-{notice}"));
    let info = dir.file("starts.txt");
    let mut launcher = WinLauncher::new(stub());
    launcher.extra_args = vec![
        "--stub".into(),
        mode.into(),
        "--stub-notice".into(),
        notice.into(),
        "--stub-pid-file".into(),
        info.clone().into(),
    ];
    let supervisor = Supervisor::spawn(
        Box::new(launcher),
        Box::new(Numbered(0)),
        timings,
        RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(20)]),
        Box::new(|_| {}),
    );
    Rig {
        supervisor,
        info,
        _dir: dir,
    }
}

/// The generation the stand-in of `pid` says by default.
fn generation_of(pid: u32) -> String {
    format!("{pid:08x}-0000-4000-8000-000000000000")
}

fn launch(number: u64) -> LaunchId {
    LaunchId {
        incarnation: 9,
        number,
    }
}

/// A value `name=<n>` of a start line.
fn field(line: &str, name: &str) -> String {
    let at = line.find(&format!(" {name}=")).unwrap() + name.len() + 2;
    let rest = &line[at..];
    if rest.starts_with('[') {
        return rest[..=rest.find(']').unwrap()].to_owned();
    }
    rest.split_whitespace().next().unwrap().to_owned()
}

#[test]
fn a_childs_notice_is_confirmed_for_its_own_start_and_a_restart_never_carries_it() {
    // The notice comes 700 ms after the child runs: awaited for 10 s here (as in the product), so
    // a busy machine does not make the budget run out first.
    let rig = notice_rig_timed(
        "serve",
        "late",
        Timings {
            start_timeout: Duration::from_secs(10),
            ..timings()
        },
    );
    rig.supervisor.send(Command::Start);
    let first = wait_state(&rig, "the first generation", |s| {
        matches!(s.generation, RunningGeneration::Confirmed { .. })
    });
    let pid = first.pid.unwrap();
    assert_eq!(first.state, ServerState::Running);
    assert_eq!(
        first.generation,
        RunningGeneration::Confirmed {
            launch: launch(1),
            generation: generation_of(pid)
        }
    );
    // Restart: the new child says its own generation 700 ms after it runs. Every report about the
    // new child until then is unverified for the new start; the old generation never shows again.
    rig.supervisor.send(Command::Restart);
    let mut seen_unverified = false;
    let second = loop {
        let shot = rig.supervisor.snapshot();
        if let Some(new_pid) = shot.pid.filter(|p| *p != pid) {
            match &shot.generation {
                RunningGeneration::Unverified(of) => {
                    assert_eq!(*of, launch(2));
                    seen_unverified = true;
                }
                RunningGeneration::Confirmed {
                    launch: of,
                    generation,
                } => {
                    assert_eq!(*of, launch(2));
                    assert_eq!(*generation, generation_of(new_pid));
                    break shot;
                }
                RunningGeneration::None => panic!("a running child with no start: {shot:?}"),
            }
        } else if shot.pid == Some(pid) {
            assert_eq!(
                shot.generation.of(shot.launch),
                Some(generation_of(pid).as_str())
            );
        } else {
            assert_eq!(shot.generation, RunningGeneration::None, "{shot:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(seen_unverified, "the new start began unverified");
    assert_eq!(second.launch, Some(launch(2)));
    // A stop takes it away.
    rig.supervisor.send(Command::Stop);
    let stopped = wait_state(&rig, "stopped", |s| s.state == ServerState::Stopped);
    assert_eq!(stopped.generation, RunningGeneration::None);
    assert_eq!(stopped.last_exit, Some(LastExit::Graceful));
}

#[test]
fn no_invalid_partial_excess_or_unended_notice_is_ever_confirmed_and_the_server_still_runs() {
    let modes = [
        "none",
        "close",
        "partial",
        "partial-close",
        "excess",
        "twice",
        "bad-version",
        "bad-uuid",
        "keep",
    ];
    std::thread::scope(|scope| {
        for mode in modes {
            scope.spawn(move || {
                let rig = notice_rig("serve", mode);
                rig.supervisor.send(Command::Start);
                let up = wait_state(&rig, "running", |s| s.state == ServerState::Running);
                // Past the start's budget (1.5 s here), the notice is given up.
                std::thread::sleep(Duration::from_millis(2000));
                let shot = rig.supervisor.snapshot();
                assert_eq!(shot.state, ServerState::Running, "{mode}");
                assert_eq!(shot.pid, up.pid, "{mode}");
                assert_eq!(
                    shot.generation,
                    RunningGeneration::Unverified(launch(1)),
                    "{mode}"
                );
                // Stopped with the notice never taken: gracefully, at once.
                let began = Instant::now();
                rig.supervisor.send(Command::Stop);
                let stopped = wait_state(&rig, "stopped", |s| s.state == ServerState::Stopped);
                assert_eq!(stopped.last_exit, Some(LastExit::Graceful), "{mode}");
                assert!(began.elapsed() < Duration::from_millis(1400), "{mode}");
                assert_eq!(stopped.generation, RunningGeneration::None, "{mode}");
            });
        }
    });
}

#[test]
fn a_stop_or_a_quit_while_the_notice_is_awaited_is_not_held_back_and_an_early_exit_leaves_none() {
    // Stopped before the notice came (the "late" stand-in says it 700 ms after it runs).
    let rig = notice_rig("serve", "late");
    rig.supervisor.send(Command::Start);
    let up = wait_state(&rig, "running", |s| s.state == ServerState::Running);
    assert_eq!(up.generation, RunningGeneration::Unverified(launch(1)));
    rig.supervisor.send(Command::Stop);
    let stopped = wait_state(&rig, "stopped", |s| s.state == ServerState::Stopped);
    assert_eq!(stopped.last_exit, Some(LastExit::Graceful));
    assert_eq!(stopped.generation, RunningGeneration::None);
    // A quit while it is awaited: the supervisor ends in its own bounded time.
    let rig = notice_rig("serve", "none");
    rig.supervisor.send(Command::Start);
    let up = wait_state(&rig, "running", |s| s.state == ServerState::Running);
    let pid = up.pid.unwrap();
    let began = Instant::now();
    assert_eq!(
        rig.supervisor
            .finish_by(Instant::now() + Duration::from_secs(10)),
        Finish::Clean
    );
    assert!(began.elapsed() < Duration::from_millis(1400));
    wait_until("it to be gone", || !alive(pid));
    // Ended before saying anything: an error, and no generation.
    let rig = notice_rig("serve", "exit");
    rig.supervisor.send(Command::Start);
    let end = wait_state(&rig, "the crash", |s| {
        matches!(s.state, ServerState::Error(_))
    });
    assert_eq!(end.generation, RunningGeneration::None);
    assert_eq!(end.launch, None);
}

/// Each child inherits exactly its own three pipe handles (management, stderr, notice), even when
/// two are started at the same moment: never another child's notice end, never the tray's.
#[test]
fn each_child_holds_only_its_own_pipes_even_when_started_side_by_side() {
    let rigs: Vec<Rig> = (0..3).map(|_| notice_rig("serve", "ok")).collect();
    for rig in &rigs {
        rig.supervisor.send(Command::Start);
    }
    for rig in &rigs {
        let up = wait_state(rig, "the generation", |s| {
            matches!(s.generation, RunningGeneration::Confirmed { .. })
        });
        let (_, line) = starts(&rig.info).remove(0);
        let mut pipes: Vec<usize> = field(&line, "pipes")
            .trim_matches(|c| c == '[' || c == ']')
            .split(',')
            .map(|n| n.trim().parse().unwrap())
            .collect();
        pipes.sort();
        let mut own: Vec<usize> = ["notice", "management", "stderr"]
            .iter()
            .map(|name| field(&line, name).parse().unwrap())
            .collect();
        own.sort();
        assert_eq!(pipes, own, "{line}");
        assert_eq!(
            up.generation.of(up.launch),
            Some(generation_of(up.pid.unwrap()).as_str())
        );
    }
    for rig in rigs {
        rig.supervisor.shutdown();
    }
}
