//! Issue #105, Slice 2C-5: the tray's administration requests against real processes on Windows:
//! a stand-in Native Host (`examples/stub_admin.rs`) that answers the protocol or misbehaves on
//! request. The real host's side of the protocol is tested in `native-host/tests/mcp_admin.rs`.
//!
//! Isolated: every test uses its own temporary application directory; nothing here reads or
//! changes the user's Memocampus data, approvals, tokens or settings, or any process it did not
//! start.
#![cfg(windows)]

use memocampus_tray::admin::{
    AdminOp, AdminOutcome, AdminReport, AdminRequest, AdminResult, AdminRunner, ApprovalEffect,
    CancelToken, NotStarted, Relation, Unknown,
};
use memocampus_tray::adminproc::ProcessAdmin;
use memocampus_tray::autostart::RunRegistry;
use memocampus_tray::controller::{Controller, ControllerState, Opener};
use memocampus_tray::quit::{await_quit, close_operations, serve, ControllerEnd, Op};
use memocampus_tray::settings::{self, Instance, Settings};
use memocampus_tray::supervisor::{LaunchSpec, Launcher};
use memocampus_tray::winproc::WinLauncher;
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};

const TRAY: &str = env!("CARGO_BIN_EXE_memocampus-tray");
const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

fn example(name: &str) -> PathBuf {
    let exe = Path::new(TRAY)
        .parent()
        .unwrap()
        .join("examples")
        .join(format!("{name}.exe"));
    assert!(exe.is_file(), "build the example first: {}", exe.display());
    exe
}

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "memocampus-tray-admin-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("app")).unwrap();
        Self(dir)
    }
    fn app(&self) -> PathBuf {
        self.0.join("app")
    }
    fn record(&self) -> PathBuf {
        self.0.join("record.jsonl")
    }
    /// What the stand-in recorded, in order.
    fn events(&self) -> Vec<Value> {
        fs::read_to_string(self.record())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn starts(&self) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|event| event["event"] == "start")
            .collect()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn runner(temp: &Temp, mode: &str, cancel: &CancelToken) -> ProcessAdmin {
    let mut admin = ProcessAdmin::new(example("stub_admin"), temp.app(), cancel.clone());
    admin.extra_args = vec![
        "--stub".into(),
        mode.into(),
        "--stub-record".into(),
        temp.record().into(),
    ];
    admin
}

fn request(id: u64, op: AdminOp) -> AdminRequest {
    AdminRequest {
        id,
        origin: 1,
        op,
        instance_id: A.into(),
        vault_path: op
            .names_a_vault()
            .then(|| r"C:\Vaults\テスト personal.sqlite3".into()),
    }
}

fn saved_request_target(temp: &Temp) {
    settings::save(
        &temp.app(),
        &Settings {
            instances: vec![Instance {
                id: A.into(),
                name: "Admin test".into(),
                description: None,
                vault_path: r"C:\Vaults\テスト personal.sqlite3".into(),
                listen_port: 8765,
                allow_hosts: Vec::new(),
                server_autostart: false,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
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

fn gone_soon(pid: u32) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn pids(temp: &Temp) -> Vec<u32> {
    temp.events()
        .iter()
        .filter(|e| e["event"] == "start" || e["event"] == "grandchild")
        .map(|e| e["pid"].as_u64().unwrap() as u32)
        .collect()
}

#[test]
fn a_request_goes_over_stdin_to_the_host_alone_and_its_answer_is_typed() {
    let temp = Temp::new("answer");
    let cancel = CancelToken::default();
    let mut admin = runner(&temp, "answer", &cancel);
    assert_eq!(
        admin.run(&request(1, AdminOp::Status)),
        AdminOutcome::Answered(AdminResult::Status(memocampus_tray::admin::StatusReport {
            approval: Relation::None,
            generation: None,
            mode: None,
            target: memocampus_tray::admin::TargetState::Present,
        }))
    );
    assert!(matches!(
        admin.run(&request(2, AdminOp::Approve)),
        AdminOutcome::Answered(AdminResult::Approved { .. })
    ));
    let AdminOutcome::Answered(AdminResult::Status(status)) =
        admin.run(&request(3, AdminOp::Status))
    else {
        panic!("a status");
    };
    assert_eq!(status.approval, Relation::ThisTarget);
    assert_eq!(
        admin.run(&request(4, AdminOp::Withdraw)),
        AdminOutcome::Answered(AdminResult::Withdrawn {
            approval: ApprovalEffect::Removed
        })
    );
    assert_eq!(
        admin.run(&request(5, AdminOp::Forget)),
        AdminOutcome::Answered(AdminResult::Forgotten {
            approval: ApprovalEffect::None
        })
    );
    // What the host was given: the flag alone on its command line (with the test's own stand-in
    // arguments), no console, pipes for stdin and stdout and NUL for stderr, the tray's
    // application directory, no database override, its own directory as the current one; and
    // the vault path in the request on stdin, never on the command line.
    let starts = temp.starts();
    assert_eq!(starts.len(), 5);
    let stub_dir = example("stub_admin").parent().unwrap().to_path_buf();
    for start in &starts {
        assert_eq!(start["args"][0], "--mcp-admin");
        assert_eq!(start["args"].as_array().unwrap().len(), 5);
        assert!(!start["args"].to_string().contains("Vaults"));
        assert_eq!(start["appDir"], temp.app().to_string_lossy().as_ref());
        assert_eq!(start["dbSet"], false);
        assert_eq!(start["consoleWindow"], false);
        assert_eq!(start["cwd"], stub_dir.to_string_lossy().as_ref());
        // FILE_TYPE_PIPE = 3, FILE_TYPE_CHAR = 2 (NUL).
        assert_eq!(
            (&start["stdin"], &start["stdout"], &start["stderr"]),
            (&3.into(), &3.into(), &2.into())
        );
    }
    let requests: Vec<Value> = temp
        .events()
        .into_iter()
        .filter(|e| e["event"] == "request")
        .map(|e| e["request"].clone())
        .collect();
    assert_eq!(
        requests[1]["vaultPath"],
        r"C:\Vaults\テスト personal.sqlite3"
    );
    assert_eq!(requests[1]["requestId"], "2");
    assert_eq!(requests[1]["op"], "grant");
    assert!(pids(&temp).into_iter().all(gone_soon));
}

#[test]
fn a_host_that_cannot_be_started_or_a_cancel_before_the_start_runs_nothing() {
    let temp = Temp::new("notstarted");
    let cancel = CancelToken::default();
    let mut missing = runner(&temp, "answer", &cancel);
    missing.exe = temp.0.join("memocampus-native-host.exe");
    assert_eq!(
        missing.run(&request(1, AdminOp::Approve)),
        AdminOutcome::NotStarted(NotStarted::ExeMissing)
    );
    // A bare name is never searched for (no PATH, no current directory).
    missing.exe = PathBuf::from("stub_admin.exe");
    assert_eq!(
        missing.run(&request(2, AdminOp::Approve)),
        AdminOutcome::NotStarted(NotStarted::ExeMissing)
    );
    // A request the host would refuse is not sent.
    let mut admin = runner(&temp, "answer", &cancel);
    let mut bad = request(3, AdminOp::Approve);
    bad.vault_path = None;
    assert!(matches!(
        admin.run(&bad),
        AdminOutcome::NotStarted(NotStarted::Request(_))
    ));
    // The quit came first.
    cancel.cancel();
    assert_eq!(
        admin.run(&request(4, AdminOp::Approve)),
        AdminOutcome::NotStarted(NotStarted::Cancelled)
    );
    assert!(temp.starts().is_empty(), "no host ever ran");
}

#[test]
fn an_answer_that_is_not_this_requests_or_not_whole_is_unknown() {
    for (mode, expected) in [
        ("wrong-id", Unknown::Mismatch),
        ("wrong-op", Unknown::Mismatch),
        ("wrong-instance", Unknown::Mismatch),
        ("two-values", Unknown::Malformed),
        ("cut", Unknown::Malformed),
        ("crash-midway", Unknown::Crashed(101)),
        ("apply-then-crash", Unknown::Crashed(101)),
        ("exit-mismatch", Unknown::ExitMismatch),
    ] {
        let temp = Temp::new(mode);
        let mut admin = runner(&temp, mode, &CancelToken::default());
        assert_eq!(
            admin.run(&request(7, AdminOp::Approve)),
            AdminOutcome::Unknown(expected),
            "{mode}"
        );
        assert_eq!(temp.starts().len(), 1, "{mode}: run once");
        assert!(pids(&temp).into_iter().all(gone_soon), "{mode}");
    }
}

#[test]
fn a_host_that_never_finishes_is_ended_at_one_deadline_with_everything_it_started() {
    for (mode, timeout_ms) in [
        ("no-read", 1500u64),
        ("hold-stdout", 1500),
        ("linger", 1500),
        ("grandchild", 1500),
    ] {
        let temp = Temp::new(mode);
        let mut admin = runner(&temp, mode, &CancelToken::default());
        admin.timeout = Duration::from_millis(timeout_ms);
        let started = Instant::now();
        assert_eq!(
            admin.run(&request(9, AdminOp::Approve)),
            AdminOutcome::Unknown(Unknown::TimedOut),
            "{mode}"
        );
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(timeout_ms),
            "{mode}: {took:?}"
        );
        assert!(
            took < Duration::from_millis(timeout_ms) + Duration::from_secs(3),
            "{mode}: one deadline, not reset: {took:?}"
        );
        let pids = pids(&temp);
        assert!(!pids.is_empty(), "{mode}");
        if mode == "grandchild" {
            assert_eq!(
                pids.len(),
                3,
                "the host, its sleeper's start and the sleeper itself"
            );
        }
        assert!(
            pids.into_iter().all(gone_soon),
            "{mode}: nothing of the job is left"
        );
    }
}

#[test]
fn a_host_that_reads_nothing_cannot_block_a_large_request() {
    // More than any pipe buffer: the writer blocks until the host is ended, and is then joined.
    let temp = Temp::new("bigrequest");
    let mut admin = runner(&temp, "no-read", &CancelToken::default());
    admin.timeout = Duration::from_millis(1000);
    let mut big = request(11, AdminOp::Approve);
    big.vault_path = Some(format!(r"C:\{}", "あ".repeat(32_000)));
    let started = Instant::now();
    assert_eq!(admin.run(&big), AdminOutcome::Unknown(Unknown::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(pids(&temp).into_iter().all(gone_soon));
}

#[test]
fn output_is_bounded_and_stderr_never_stalls_the_host() {
    let temp = Temp::new("flood-stdout");
    let mut admin = runner(&temp, "flood-stdout", &CancelToken::default());
    let started = Instant::now();
    assert_eq!(
        admin.run(&request(12, AdminOp::Status)),
        AdminOutcome::Unknown(Unknown::TooLarge)
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "ended at the limit, not the deadline"
    );
    assert!(pids(&temp).into_iter().all(gone_soon));
    // 16 MiB on stderr: discarded (NUL), the answer arrives.
    let temp = Temp::new("flood-stderr");
    let mut admin = runner(&temp, "flood-stderr", &CancelToken::default());
    assert!(matches!(
        admin.run(&request(13, AdminOp::Status)),
        AdminOutcome::Answered(AdminResult::Status(_))
    ));
}

/// Waits (bounded) until the stand-in recorded its start: the host was resumed and runs.
fn await_start(temp: &Temp) {
    let until = Instant::now() + Duration::from_secs(10);
    while temp.starts().is_empty() {
        assert!(Instant::now() < until, "the host never started");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Round 1, S2C5-R1-01, the start's commit first: the host is resumed (its start is recorded), then
/// the cancel comes; the request was sent, its result is not known, and its job is ended.
#[test]
fn a_cancel_while_the_host_runs_ends_it_at_once_and_says_the_result_is_not_known() {
    let temp = Temp::new("cancel");
    let cancel = CancelToken::default();
    let mut admin = runner(&temp, "slow", &cancel);
    let running = std::thread::spawn(move || admin.run(&request(14, AdminOp::Approve)));
    await_start(&temp);
    let cancelled = Instant::now();
    cancel.cancel();
    assert_eq!(
        running.join().unwrap(),
        AdminOutcome::Unknown(Unknown::Cancelled)
    );
    assert!(
        cancelled.elapsed() < Duration::from_millis(1500),
        "{:?}",
        cancelled.elapsed()
    );
    assert!(pids(&temp).into_iter().all(gone_soon));
}

/// Round 1, S2C5-R1-01, the cancel first: the runner is held just before the start's commit (the
/// suspended host and its helpers exist), the cancel is completed, then the runner goes on. The
/// host is never resumed: it records nothing (its first act is to record its start), and the
/// request was never sent.
#[test]
fn a_cancel_completed_just_before_the_start_is_committed_keeps_the_host_from_ever_running() {
    let temp = Temp::new("cancel-first");
    let cancel = CancelToken::default();
    let mut admin = runner(&temp, "answer", &cancel);
    let (at_commit_tx, at_commit) = mpsc::channel::<()>();
    let (go_tx, go) = mpsc::channel::<()>();
    admin.before_commit = Some(Box::new(move || {
        at_commit_tx.send(()).unwrap();
        go.recv().unwrap();
    }));
    let running = std::thread::spawn(move || admin.run(&request(16, AdminOp::Approve)));
    at_commit.recv_timeout(Duration::from_secs(10)).unwrap();
    // The runner already found the token clear before it got here: this is the window.
    cancel.cancel();
    go_tx.send(()).unwrap();
    assert_eq!(
        running.join().unwrap(),
        AdminOutcome::NotStarted(NotStarted::Cancelled)
    );
    // Had it been resumed at any point, its record would show it by now.
    std::thread::sleep(Duration::from_millis(500));
    assert!(temp.starts().is_empty(), "the host never ran");
    assert!(!temp.app().join(format!("stub-approved-{A}")).exists());
}

/// Round 1, S2C5-R1-04: a deadline that passed before the start's commit is `NotStarted(TimedOut)`,
/// apart from a cancel; with both, the cancel is reported.
#[test]
fn a_deadline_passed_before_the_start_is_not_started_and_told_apart_from_a_cancel() {
    let temp = Temp::new("deadline-first");
    let cancel = CancelToken::default();
    let mut admin = runner(&temp, "answer", &cancel);
    admin.timeout = Duration::ZERO;
    assert_eq!(
        admin.run(&request(17, AdminOp::Approve)),
        AdminOutcome::NotStarted(NotStarted::TimedOut)
    );
    // Both hold at the commit: the cancel (completed while the runner is held there) wins.
    let (at_commit_tx, at_commit) = mpsc::channel::<()>();
    let (go_tx, go) = mpsc::channel::<()>();
    admin.before_commit = Some(Box::new(move || {
        at_commit_tx.send(()).unwrap();
        go.recv().unwrap();
    }));
    let running = std::thread::spawn(move || admin.run(&request(18, AdminOp::Approve)));
    at_commit.recv_timeout(Duration::from_secs(10)).unwrap();
    cancel.cancel();
    go_tx.send(()).unwrap();
    assert_eq!(
        running.join().unwrap(),
        AdminOutcome::NotStarted(NotStarted::Cancelled)
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(temp.starts().is_empty(), "the host never ran");
}

#[test]
fn ending_an_administration_job_ends_no_mcp_server() {
    let temp = Temp::new("isolation");
    // An MCP server stand-in, started as the supervisor starts one (its own job).
    let mut launcher = WinLauncher::new(example("stub_mcp"));
    launcher.extra_args = vec!["--stub".into(), "idle".into()];
    let mut server = launcher
        .launch(&LaunchSpec { args: Vec::new() })
        .unwrap()
        .child;
    server.resume().unwrap();
    let server_pid = server.pid();
    let mut admin = runner(&temp, "no-read", &CancelToken::default());
    admin.timeout = Duration::from_millis(500);
    assert_eq!(
        admin.run(&request(15, AdminOp::Approve)),
        AdminOutcome::Unknown(Unknown::TimedOut)
    );
    assert!(pids(&temp).into_iter().all(gone_soon));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        alive(server_pid),
        "the server's job is not the administration's"
    );
    assert_eq!(server.try_exit().unwrap(), None);
    server.terminate().unwrap();
}

/// A registry nothing is ever written to, and an opener that opens nothing.
struct NoRegistry;
impl RunRegistry for NoRegistry {
    fn run_value(&self) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn set_run_value(&self, _: &str) -> io::Result<()> {
        Err(io::Error::other("not in this test"))
    }
    fn delete_run_value(&self) -> io::Result<()> {
        Err(io::Error::other("not in this test"))
    }
    fn approved_bytes(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
}
struct NoOpen;
impl Opener for NoOpen {
    fn open(&mut self, _: &Path) -> io::Result<()> {
        Ok(())
    }
}

/// The operations thread with a controller whose runner is `admin`.
struct Ops {
    tx: Option<mpsc::Sender<Op>>,
    done: mpsc::Receiver<memocampus_tray::quit::ControllerExit>,
    published: Arc<Mutex<Vec<ControllerState>>>,
    thread: std::thread::JoinHandle<()>,
}

fn operations(temp: &Temp, admin: ProcessAdmin) -> Ops {
    let controller = Controller::new(
        temp.app(),
        temp.0.join("memocampus-tray.exe"),
        Box::new(NoRegistry),
        Box::new(NoOpen),
    )
    .with_admin(Box::new(admin));
    let (tx, rx) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let published: Arc<Mutex<Vec<ControllerState>>> = Arc::default();
    let sink = Arc::clone(&published);
    let thread = std::thread::spawn(move || {
        serve(
            controller,
            false,
            rx,
            move |state| sink.lock().unwrap().push(state),
            done_tx,
        )
    });
    Ops {
        tx: Some(tx),
        done,
        published,
        thread,
    }
}

fn reports(ops: &Ops) -> Vec<AdminReport> {
    let mut seen: Vec<AdminReport> = Vec::new();
    for state in ops.published.lock().unwrap().iter() {
        if let Some(report) = &state.admin {
            if seen.last() != Some(report) {
                seen.push(report.clone());
            }
        }
    }
    seen
}

#[test]
fn controller_rechecks_the_saved_revision_instance_and_target_before_starting_admin() {
    let temp = Temp::new("checked");
    saved_request_target(&temp);
    let cancel = CancelToken::default();
    let mut controller = Controller::new(
        temp.app(),
        temp.0.join("memocampus-tray.exe"),
        Box::new(NoRegistry),
        Box::new(NoOpen),
    )
    .with_admin(Box::new(runner(&temp, "answer", &cancel)));
    let revision = controller.state().revision;
    controller.admin_checked(request(1, AdminOp::Approve), revision + 1);
    assert_eq!(
        controller.state().admin.unwrap().outcome,
        AdminOutcome::NotStarted(NotStarted::SettingsChanged)
    );
    let mut wrong_target = request(2, AdminOp::Approve);
    wrong_target.vault_path = Some(r"C:\Vaults\wrong.sqlite3".into());
    controller.admin_checked(wrong_target, revision);
    assert_eq!(
        controller.state().admin.unwrap().outcome,
        AdminOutcome::NotStarted(NotStarted::SettingsChanged)
    );
    let mut wrong_id = request(3, AdminOp::Withdraw);
    wrong_id.instance_id = "7c9e6679-7425-40de-944b-e07fc1f90ae7".into();
    controller.admin_checked(wrong_id, revision);
    assert_eq!(
        controller.state().admin.unwrap().outcome,
        AdminOutcome::NotStarted(NotStarted::SettingsChanged)
    );
    assert!(temp.starts().is_empty());
    controller.admin_checked(request(4, AdminOp::Status), revision);
    assert!(matches!(
        controller.state().admin.unwrap().outcome,
        AdminOutcome::Answered(AdminResult::Status(_))
    ));
    assert_eq!(temp.starts().len(), 1);
}

#[test]
fn a_change_whose_answer_was_lost_is_not_retried_and_a_status_tells_the_state_now() {
    let temp = Temp::new("lost");
    saved_request_target(&temp);
    let settings_before = fs::read(settings::path(&temp.app())).unwrap();
    let cancel = CancelToken::default();
    let ops = operations(&temp, runner(&temp, "apply-then-crash", &cancel));
    let tx = ops.tx.as_ref().unwrap();
    tx.send(Op::Admin(request(21, AdminOp::Approve), 1))
        .unwrap();
    let Ops {
        tx,
        done,
        published,
        thread,
    } = ops;
    drop(tx);
    let report = await_quit(|| true, &done, Duration::from_secs(20));
    assert_eq!(report.controller, ControllerEnd::Completed);
    thread.join().unwrap();
    let ops = Ops {
        tx: None,
        done,
        published,
        thread: std::thread::spawn(|| {}),
    };
    let seen = reports(&ops);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].request.id, 21);
    assert_eq!(
        seen[0].outcome,
        AdminOutcome::Unknown(Unknown::Crashed(101))
    );
    assert!(seen[0].outcome.may_have_changed(AdminOp::Approve));
    // Exactly one run of the host: never retried. The change it made stays made.
    assert_eq!(temp.starts().len(), 1);
    let marker = temp.app().join(format!("stub-approved-{A}"));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "1");
    // A separate status sees the approval as it is now (which says nothing about whether the
    // earlier request did it), and changes nothing.
    let mut status = runner(&temp, "answer", &cancel);
    let AdminOutcome::Answered(AdminResult::Status(now)) =
        status.run(&request(22, AdminOp::Status))
    else {
        panic!("a status");
    };
    assert_eq!(now.approval, Relation::ThisTarget);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "1");
    // The settings were never touched by any of it.
    assert_eq!(
        fs::read(settings::path(&temp.app())).unwrap(),
        settings_before
    );
    let states = ops.published.lock().unwrap();
    assert!(states
        .windows(2)
        .all(|pair| pair[0].revision == pair[1].revision));
}

#[test]
fn the_quit_does_not_wait_for_an_administration_request_and_starts_no_queued_one() {
    let temp = Temp::new("quit");
    saved_request_target(&temp);
    let cancel = CancelToken::default();
    let mut admin = runner(&temp, "no-read", &cancel);
    admin.timeout = Duration::from_secs(20);
    let ops = operations(&temp, admin);
    let tx = ops.tx.as_ref().unwrap();
    tx.send(Op::Admin(request(31, AdminOp::Approve), 1))
        .unwrap();
    tx.send(Op::Admin(request(32, AdminOp::Withdraw), 1))
        .unwrap();
    // The first is running (its host has started) before the quit comes.
    await_start(&temp);
    // The quit's own closing of the operations (`quit::close_operations`, as `begin_quit` calls
    // it): the cancel, then the queue closed. Bounded as the session's end is (2.5 s), far below
    // the request's own 20 s. The controller's path only: the UI, its session end and the
    // supervisors are not part of this test (Slice 2C-6).
    let Ops {
        mut tx,
        done,
        published,
        thread,
    } = ops;
    let began = Instant::now();
    close_operations(&cancel, &mut tx);
    assert!(tx.is_none());
    let report = await_quit(|| true, &done, Duration::from_millis(2500));
    assert_eq!(
        report.controller,
        ControllerEnd::Completed,
        "{:?}",
        began.elapsed()
    );
    assert!(began.elapsed() < Duration::from_millis(2500));
    thread.join().unwrap();
    let ops = Ops {
        tx: None,
        done,
        published,
        thread: std::thread::spawn(|| {}),
    };
    let seen = reports(&ops);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(
        (seen[0].request.id, &seen[0].outcome),
        (31, &AdminOutcome::Unknown(Unknown::Cancelled))
    );
    assert_eq!(
        (seen[1].request.id, &seen[1].outcome),
        (32, &AdminOutcome::NotStarted(NotStarted::Cancelled))
    );
    assert_eq!(
        temp.starts().len(),
        1,
        "the queued request never started a host"
    );
    assert!(pids(&temp).into_iter().all(gone_soon));
}
