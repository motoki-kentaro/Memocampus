//! The instance manager against scripted children (no process is started): several supervisors at
//! once, each instance on its own, the settings changes and the quit.

use super::*;
use crate::admin::{
    AdminOp, AdminOutcome, AdminRequest, AdminResult, AdminRunner, ApprovalEffect, DirectoryEffect,
    Effects, Unknown,
};
use crate::controller::{DeleteOutcome, DeleteRequest};
use crate::settings::{Instance, Settings};
use crate::state::{ErrorKind, LastExit, RestartPolicy, ServerState, Snapshot};
use crate::supervisor::{LaunchError, LaunchSpec, Launched, Launcher, ManagedChild, Timings};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
const C: &str = "16fd2706-8baf-433b-82eb-8c7fada847da";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Says it listens; leaves when asked.
    Serve,
    /// Says it listens, then ends with 101.
    Crash,
    /// Refuses the vault and ends with 2.
    Refuse,
    /// Says it listens; ignores a stop request (terminated after the stop timeout).
    Hang,
    /// Like `Serve`, but its launch stops after the process was created (suspended) and before the
    /// supervisor reaches the commit, until the test releases it (`Rig::release`).
    Paused,
    /// Like `Hang`, and a termination does not end it either: its exit is never seen.
    Unkillable,
    /// Panics in the supervisor's thread when it is polled while it runs.
    Panic,
    /// Leaves when asked, but only once every `Meet` child has been asked (or after 3 s, which is
    /// then recorded as a failure): asked one at a time, the first would wait for the others in
    /// vain. Parallelism without a clock.
    Meet,
    /// Its start is committed, then resuming it fails (it never runs).
    ResumeFails,
}

/// Where `Mode::Meet` children wait for each other.
#[derive(Default)]
struct Meeting {
    /// (asked so far, how many are expected)
    count: Mutex<(usize, usize)>,
    all_here: Condvar,
    /// A child gave up waiting: the stops were not asked side by side.
    missed: AtomicBool,
}

/// Every supervisor made: its instance, incarnation and tracker.
type Trackers = Arc<Mutex<Vec<(String, Incarnation, Arc<crate::supervisor::Tracker>)>>>;
/// Every child that was let run (resumed), by instance.
type Resumed = Arc<Mutex<Vec<String>>>;

type Modes = Arc<Mutex<HashMap<String, Mode>>>;
/// Every launch: the instance it was for and its arguments.
type Launches = Arc<Mutex<Vec<(String, Vec<String>)>>>;

struct FakeChild {
    id: String,
    meeting: Arc<Meeting>,
    /// When it was resumed: it runs only from then on.
    running: Arc<Mutex<Option<Instant>>>,
    mode: Mode,
    stopped: bool,
    terminated: bool,
    resumed: Resumed,
    /// Its line is in the channel: only then can it exit by itself (a refusal is read before the
    /// exit, by order, not by timing).
    said: Arc<AtomicBool>,
}

impl ManagedChild for FakeChild {
    fn pid(&self) -> u32 {
        4242
    }
    fn resume(&mut self) -> io::Result<()> {
        if self.mode == Mode::ResumeFails {
            return Err(io::Error::other("scripted: the resume fails"));
        }
        self.resumed.lock().unwrap().push(self.id.clone());
        *self.running.lock().unwrap() = Some(Instant::now());
        Ok(())
    }
    fn try_exit(&mut self) -> io::Result<Option<i32>> {
        if self.terminated {
            return Ok(Some(1));
        }
        let Some(born) = *self.running.lock().unwrap() else {
            return Ok(None); // suspended
        };
        if self.mode == Mode::Panic {
            panic!("a scripted panic in the supervisor's thread");
        }
        let said = self.said.load(Ordering::SeqCst);
        let after = |ms| born.elapsed() >= Duration::from_millis(ms);
        Ok(
            if self.stopped && !matches!(self.mode, Mode::Hang | Mode::Unkillable) {
                Some(0)
            } else if self.mode == Mode::Crash && said && after(80) {
                Some(101)
            } else if self.mode == Mode::Refuse && said {
                Some(2)
            } else {
                None
            },
        )
    }
    fn request_stop(&mut self) -> io::Result<()> {
        if self.mode == Mode::Meet {
            let meeting = &self.meeting;
            let mut count = meeting.count.lock().unwrap();
            count.0 += 1;
            meeting.all_here.notify_all();
            let (count, waited) = meeting
                .all_here
                .wait_timeout_while(count, Duration::from_secs(3), |(here, of)| here < of)
                .unwrap();
            if waited.timed_out() {
                meeting.missed.store(true, Ordering::SeqCst);
            }
            drop(count);
        }
        self.stopped = true;
        Ok(())
    }
    fn terminate(&mut self) -> io::Result<()> {
        self.terminated = self.mode != Mode::Unkillable;
        Ok(())
    }
}

struct FakeLauncher {
    id: String,
    modes: Modes,
    launches: Launches,
    resumed: Resumed,
    pause: Arc<PauseGate>,
    meeting: Arc<Meeting>,
}

/// Where a `Mode::Paused` launch waits: it says it is inside, then waits to be released.
struct PauseGate {
    entered: Mutex<Sender<String>>,
    release: Mutex<Receiver<()>>,
}

impl Launcher for FakeLauncher {
    fn launch(&mut self, spec: &LaunchSpec) -> Result<Launched, LaunchError> {
        let args: Vec<String> = spec
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        self.launches
            .lock()
            .unwrap()
            .push((self.id.clone(), args.clone()));
        let mode = *self
            .modes
            .lock()
            .unwrap()
            .get(&self.id)
            .unwrap_or(&Mode::Serve);
        let port = args
            .iter()
            .position(|a| a == "--listen")
            .and_then(|at| args.get(at + 1))
            .and_then(|listen| listen.rsplit(':').next())
            .unwrap_or("0")
            .to_owned();
        let running = Arc::new(Mutex::new(None::<Instant>));
        let ran = Arc::clone(&running);
        let said = Arc::new(AtomicBool::new(false));
        let says = Arc::clone(&said);
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            // Says nothing before it runs.
            let until = Instant::now() + Duration::from_secs(30);
            while ran.lock().unwrap().is_none() {
                if Instant::now() >= until {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let line = match mode {
                Mode::Refuse => "memocampus-mcp: vault refused: vault_publication_pending".into(),
                _ => format!("memocampus-mcp: listening on http://127.0.0.1:{port}/mcp"),
            };
            let _ = send.send(line);
            says.store(true, Ordering::SeqCst);
        });
        if mode == Mode::Paused {
            let _ = self.pause.entered.lock().unwrap().send(self.id.clone());
            let _ = self
                .pause
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
        Ok(Launched {
            child: Box::new(FakeChild {
                id: self.id.clone(),
                meeting: Arc::clone(&self.meeting),
                running,
                mode,
                stopped: false,
                terminated: false,
                resumed: Arc::clone(&self.resumed),
                said,
            }),
            lines,
        })
    }
}

type Report = (String, Incarnation, Snapshot);

struct TestSpawner {
    modes: Modes,
    launches: Launches,
    resumed: Resumed,
    pause: Arc<PauseGate>,
    reports: Sender<Report>,
    timings: Timings,
    /// The wait before a restart after a crash.
    backoff: Arc<Mutex<Duration>>,
    meeting: Arc<Meeting>,
    /// Every supervisor made, by instance and incarnation (to reach one past the manager).
    trackers: Trackers,
}

impl Spawner for TestSpawner {
    fn spawn(&mut self, id: &str, incarnation: Incarnation, source: SpecSource) -> Supervisor {
        let reports = self.reports.clone();
        let owner = id.to_owned();
        let supervisor = Supervisor::spawn(
            Box::new(FakeLauncher {
                id: id.to_owned(),
                modes: Arc::clone(&self.modes),
                launches: Arc::clone(&self.launches),
                resumed: Arc::clone(&self.resumed),
                pause: Arc::clone(&self.pause),
                meeting: Arc::clone(&self.meeting),
            }),
            source,
            self.timings,
            RestartPolicy::new(
                2,
                Duration::from_secs(60),
                vec![*self.backoff.lock().unwrap()],
            ),
            Box::new(move |snapshot| {
                let _ = reports.send((owner.clone(), incarnation, snapshot.clone()));
            }),
        );
        self.trackers
            .lock()
            .unwrap()
            .push((id.to_owned(), incarnation, supervisor.tracker()));
        supervisor
    }
}

fn fast() -> Timings {
    Timings {
        start_timeout: Duration::from_secs(5),
        stop_timeout: Duration::from_millis(300),
        kill_wait: Duration::from_millis(200),
        poll: Duration::from_millis(5),
    }
}

struct Rig {
    manager: InstanceManager,
    reports: Receiver<Report>,
    modes: Modes,
    launches: Launches,
    resumed: Resumed,
    /// Told the instance id when a paused launch is inside; and its release.
    entered: Receiver<String>,
    release: Sender<()>,
    trackers: Trackers,
    backoff: Arc<Mutex<Duration>>,
    meeting: Arc<Meeting>,
}

fn rig() -> Rig {
    let dir = crate::deletions::tests::Dir::new();
    rig_in(&dir.0)
}

fn rig_in(app_dir: &Path) -> Rig {
    let (tx, reports) = mpsc::channel();
    let modes: Modes = Arc::default();
    let launches: Launches = Arc::default();
    let resumed: Resumed = Arc::default();
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let trackers = Arc::default();
    let backoff = Arc::new(Mutex::new(Duration::from_millis(10)));
    let meeting: Arc<Meeting> = Arc::default();
    let manager = InstanceManager::new(
        Box::new(TestSpawner {
            modes: Arc::clone(&modes),
            launches: Arc::clone(&launches),
            resumed: Arc::clone(&resumed),
            pause: Arc::new(PauseGate {
                entered: Mutex::new(entered_tx),
                release: Mutex::new(release_rx),
            }),
            reports: tx,
            timings: fast(),
            backoff: Arc::clone(&backoff),
            meeting: Arc::clone(&meeting),
            trackers: Arc::clone(&trackers),
        }),
        app_dir,
    );
    Rig {
        manager,
        reports,
        modes,
        launches,
        resumed,
        entered,
        release,
        trackers,
        backoff,
        meeting,
    }
}

impl Rig {
    fn mode(&self, id: &str, mode: Mode) {
        self.modes.lock().unwrap().insert(id.into(), mode);
    }

    /// Delivers the supervisors' reports, as the UI thread does, until `condition` holds.
    fn until(&mut self, what: &str, condition: impl Fn(&InstanceManager) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition(&self.manager) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {:#?}",
                self.states()
            );
            if let Ok((id, incarnation, snapshot)) =
                self.reports.recv_timeout(Duration::from_millis(20))
            {
                self.manager.on_snapshot(&id, incarnation, snapshot);
            }
        }
    }

    /// Delivers whatever arrives during `ms` (to see that nothing more happens).
    fn settle(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if let Ok((id, incarnation, snapshot)) =
                self.reports.recv_timeout(Duration::from_millis(10))
            {
                self.manager.on_snapshot(&id, incarnation, snapshot);
            }
        }
    }

    fn states(&self) -> Vec<(String, ServerState)> {
        self.manager
            .statuses()
            .into_iter()
            .map(|s| (s.id, s.snapshot.state))
            .collect()
    }

    /// Waits until a paused launch of `id` is inside (the process exists, not yet committed).
    fn wait_entered(&self, id: &str) {
        let got = self
            .entered
            .recv_timeout(Duration::from_secs(5))
            .expect("a paused launch was reached");
        assert_eq!(got, id);
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }

    fn resumed_of(&self, id: &str) -> usize {
        self.resumed
            .lock()
            .unwrap()
            .iter()
            .filter(|owner| *owner == id)
            .count()
    }

    fn launches_of(&self, id: &str) -> Vec<Vec<String>> {
        self.launches
            .lock()
            .unwrap()
            .iter()
            .filter(|(owner, _)| owner == id)
            .map(|(_, args)| args.clone())
            .collect()
    }
}

fn state_of(manager: &InstanceManager, id: &str) -> ServerState {
    manager
        .statuses()
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.snapshot.state)
        .unwrap_or(ServerState::Stopped)
}

fn status_of(manager: &InstanceManager, id: &str) -> Status {
    manager.statuses().into_iter().find(|s| s.id == id).unwrap()
}

fn is(manager: &InstanceManager, id: &str, state: ServerState) -> bool {
    state_of(manager, id) == state
}

fn instance(id: &str, name: &str, port: u16) -> Instance {
    Instance {
        id: id.into(),
        name: name.into(),
        description: None,
        vault_path: format!(r"C:\Vaults\{name}.sqlite3"),
        listen_port: port,
        allow_hosts: Vec::new(),
        server_autostart: true,
    }
}

fn settings(instances: Vec<Instance>) -> Settings {
    Settings {
        instances,
        ..Settings::default()
    }
}

fn two() -> Settings {
    settings(vec![
        instance(A, "Personal", 8765),
        instance(B, "Work", 8766),
    ])
}

#[test]
fn each_instance_has_its_own_supervisor_and_its_own_arguments() {
    let mut rig = rig();
    let changes = rig.manager.apply(&two());
    assert_eq!(changes, [Change::Added(A.into()), Change::Added(B.into())]);
    // Nothing starts by being configured.
    rig.settle(100);
    assert!(rig.launches.lock().unwrap().is_empty());
    assert_eq!(rig.manager.autostart(), [A.to_owned(), B.to_owned()]);
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let (a, b) = (rig.launches_of(A), rig.launches_of(B));
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    assert_eq!(&a[0][..2], ["--instance", A]);
    assert_eq!(&b[0][..2], ["--instance", B]);
    assert!(a[0].contains(&"127.0.0.1:8765".to_owned()));
    assert!(b[0].contains(&"127.0.0.1:8766".to_owned()));
    assert_eq!(status_of(&rig.manager, A).snapshot.port, Some(8765));
    assert_eq!(status_of(&rig.manager, B).snapshot.port, Some(8766));
}

#[test]
fn stopping_starting_or_restarting_one_instance_leaves_the_other_alone() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let b_before = status_of(&rig.manager, B).snapshot.seq;
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    assert!(is(&rig.manager, B, ServerState::Running));
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.restart(A).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.launches_of(A).len() < 3 {
        assert!(Instant::now() < deadline, "the restart launched again");
        rig.settle(10);
    }
    rig.until("A running again", |m| is(m, A, ServerState::Running));
    // B was launched once and reported nothing new.
    assert_eq!(rig.launches_of(B).len(), 1);
    assert_eq!(status_of(&rig.manager, B).snapshot.seq, b_before);
}

#[test]
fn a_crash_loop_or_a_refusal_of_one_instance_stops_no_other() {
    let mut rig = rig();
    rig.mode(A, Mode::Crash);
    rig.mode(C, Mode::Refuse);
    rig.manager.apply(&settings(vec![
        instance(A, "Crashing", 9001),
        instance(B, "Fine", 9002),
        instance(C, "Refused", 9003),
    ]));
    rig.manager.autostart();
    rig.until("A gives up, C refused, B runs", |m| {
        is(m, A, ServerState::Error(ErrorKind::CrashLoop))
            && is(
                m,
                C,
                ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into())),
            )
            && is(m, B, ServerState::Running)
    });
    // A: the first start and two restarts (its own policy), then no more. C: never retried.
    rig.settle(200);
    assert_eq!(rig.launches_of(A).len(), 3);
    assert_eq!(rig.launches_of(C).len(), 1);
    assert_eq!(rig.launches_of(B).len(), 1);
    assert!(is(&rig.manager, B, ServerState::Running));
}

#[test]
fn the_order_of_the_settings_never_changes_which_supervisor_is_whose() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let before: Vec<(String, Incarnation)> = rig
        .manager
        .statuses()
        .into_iter()
        .map(|s| (s.id, s.incarnation))
        .collect();
    let layout = rig.manager.layout();
    // Reordered (and B renamed): the same supervisors, in the new order.
    let mut reordered = two();
    reordered.instances.reverse();
    reordered.instances[0].name = "Work renamed".into();
    rig.manager.apply(&reordered);
    let after: Vec<(String, Incarnation)> = rig
        .manager
        .statuses()
        .into_iter()
        .map(|s| (s.id, s.incarnation))
        .collect();
    assert_eq!(after, [before[1].clone(), before[0].clone()]);
    assert_ne!(rig.manager.layout(), layout, "the menu is rebuilt");
    rig.manager.stop(B).unwrap();
    rig.until("B stopped", |m| is(m, B, ServerState::Stopped));
    assert!(is(&rig.manager, A, ServerState::Running));
    // Nothing was restarted by the reload.
    assert_eq!(rig.launches_of(A).len(), 1);
    assert_eq!(rig.launches_of(B).len(), 1);
}

#[test]
fn an_unknown_instance_is_refused_and_changes_nothing() {
    let rig = rig();
    let mut rig = rig;
    rig.manager.apply(&two());
    for id in [C, "", "Personal", "8765", "0"] {
        assert_eq!(rig.manager.start(id), Err(Refusal::UnknownInstance), "{id}");
        assert_eq!(rig.manager.stop(id), Err(Refusal::UnknownInstance), "{id}");
        assert_eq!(
            rig.manager.restart(id),
            Err(Refusal::UnknownInstance),
            "{id}"
        );
    }
    rig.settle(50);
    assert!(rig.launches.lock().unwrap().is_empty());
}

#[test]
fn a_late_report_from_a_replaced_supervisor_never_overwrites_the_new_one() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let old = status_of(&rig.manager, A).incarnation;
    // A is removed (its supervisor retires), then named again: a new supervisor.
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.until("A's server stopped", |m| is(m, A, ServerState::Stopped));
    rig.manager.apply(&two());
    let new = status_of(&rig.manager, A).incarnation;
    assert_ne!(old, new);
    assert_eq!(status_of(&rig.manager, A).hold, None);
    // A report of the old supervisor, however new it claims to be, is dropped.
    let mut stale = Snapshot::initial();
    stale.state = ServerState::Running;
    stale.port = Some(8765);
    stale.seq = u64::MAX;
    assert!(!rig.manager.on_snapshot(A, old, stale));
    assert!(is(&rig.manager, A, ServerState::Stopped));
    // An older report of the current one is dropped too.
    rig.manager.start(A).unwrap();
    rig.until("A running again", |m| is(m, A, ServerState::Running));
    let mut older = Snapshot::initial();
    older.state = ServerState::Stopped;
    assert!(!rig.manager.on_snapshot(A, new, older));
    assert!(is(&rig.manager, A, ServerState::Running));
    // And a report for an id nobody has.
    assert!(!rig.manager.on_snapshot(C, new, Snapshot::initial()));
}

#[test]
fn start_all_starts_what_is_stopped_and_stop_all_stops_everything_without_restarting() {
    let mut rig = rig();
    let mut three = two();
    three.instances.push(instance(C, "Third", 8767));
    rig.manager.apply(&three);
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    assert!(rig.manager.can_start_all());
    // A runs: not restarted. B and C start.
    let started = rig.manager.start_all();
    assert_eq!(started, [B.to_owned(), C.to_owned()]);
    rig.until("all running", |m| {
        [A, B, C].iter().all(|id| is(m, id, ServerState::Running))
    });
    assert_eq!(
        rig.launches_of(A).len(),
        1,
        "a running instance is not restarted"
    );
    assert!(!rig.manager.can_start_all());
    assert!(rig.manager.can_stop_all());
    rig.manager.stop_all();
    rig.until("all stopped", |m| {
        [A, B, C].iter().all(|id| is(m, id, ServerState::Stopped))
    });
    for id in [A, B, C] {
        assert_eq!(
            status_of(&rig.manager, id).snapshot.last_exit,
            Some(LastExit::Graceful)
        );
    }
    assert!(!rig.manager.can_stop_all());
}

#[test]
fn stop_all_does_not_wait_for_one_stop_before_the_next() {
    // Each child leaves only once both have been asked to stop: asked one after the other, the
    // first would wait for the second in vain (recorded as missed after 3 s). No clock decides.
    let mut rig = rig();
    rig.mode(A, Mode::Meet);
    rig.mode(B, Mode::Meet);
    rig.meeting.count.lock().unwrap().1 = 2;
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let began = Instant::now();
    rig.manager.stop_all();
    // The call itself only sends: it returns long before any stop could have been waited for.
    assert!(began.elapsed() < Duration::from_secs(1));
    rig.until("both stopped", |m| {
        is(m, A, ServerState::Stopped) && is(m, B, ServerState::Stopped)
    });
    assert!(
        !rig.meeting.missed.load(Ordering::SeqCst),
        "the stops were asked side by side"
    );
    for id in [A, B] {
        assert_eq!(
            status_of(&rig.manager, id).snapshot.last_exit,
            Some(LastExit::Graceful)
        );
    }
}

#[test]
fn the_quit_stops_every_supervisor_in_parallel_within_one_bound() {
    // Three children that each leave only once all three have been asked: the quit asks them side
    // by side, or one of them waits in vain (and that is recorded).
    let mut rig = rig();
    for id in [A, B, C] {
        rig.mode(id, Mode::Meet);
    }
    rig.meeting.count.lock().unwrap().1 = 3;
    let mut three = two();
    three.instances.push(instance(C, "Third", 8767));
    rig.manager.apply(&three);
    rig.manager.autostart();
    rig.until("all running", |m| {
        [A, B, C].iter().all(|id| is(m, id, ServerState::Running))
    });
    let supervisors = rig.manager.begin_quit();
    assert_eq!(supervisors.len(), 3);
    // No operation is accepted once the quit began.
    assert_eq!(rig.manager.start(A), Err(Refusal::Quitting));
    assert_eq!(rig.manager.stop(A), Err(Refusal::Quitting));
    assert!(rig.manager.start_all().is_empty() && rig.manager.stop_all().is_empty());
    assert!(rig.manager.apply(&two()).is_empty());
    assert!(finish_all(
        supervisors,
        Instant::now() + Duration::from_secs(10)
    ));
    assert!(
        !rig.meeting.missed.load(Ordering::SeqCst),
        "side by side, not in turn"
    );
    rig.settle(50);
    for id in [A, B, C] {
        assert!(is(&rig.manager, id, ServerState::Stopped), "{id}");
    }
}

#[test]
fn a_quit_that_runs_out_of_time_says_so_and_does_not_wait_longer() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager
        .apply(&settings(vec![instance(A, "Hanging", 9001)]));
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let began = Instant::now();
    let supervisors = rig.manager.begin_quit();
    // A deadline shorter than its stop timeout: reported as not done, and returned on time.
    assert!(!finish_all(supervisors, began + Duration::from_millis(100)));
    assert!(began.elapsed() < Duration::from_millis(250));
}

#[cfg(windows)]
#[test]
fn deferred_quit_rejects_a_suspended_launch_while_another_server_is_running() {
    let mut rig = rig();
    rig.mode(B, Mode::Paused);
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.wait_entered(B);
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let close = rig.manager.launch_quit_gate();
    close();
    rig.release();
    rig.until("B prepared launch settled", |m| {
        !is(m, B, ServerState::Starting)
    });
    assert_eq!(rig.resumed_of(B), 0);
    let status = status_of(&rig.manager, B);
    assert_eq!(status.snapshot.launch, None);
    assert_eq!(
        status.snapshot.generation,
        crate::state::RunningGeneration::None
    );
    assert!(finish_all(
        rig.manager.begin_quit(),
        Instant::now() + Duration::from_secs(2)
    ));
}

#[test]
fn quit_stops_two_supervisors_while_the_controller_cancels_management() {
    use crate::quit::{await_quit, close_operations, serve, Op};

    struct StatusStub<F>(F);
    impl<F: FnMut() -> AdminOutcome + Send> AdminRunner for StatusStub<F> {
        fn run(&mut self, request: &AdminRequest) -> AdminOutcome {
            assert_eq!(request.op, AdminOp::Status);
            (self.0)()
        }
    }

    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    for id in [A, B] {
        rig.mode(id, Mode::Meet);
    }
    rig.meeting.count.lock().unwrap().1 = 2;
    rig.manager.autostart();
    rig.until("both running", |m| {
        [A, B].iter().all(|id| is(m, id, ServerState::Running))
    });
    let cancel = CancelToken::default();
    let cancellation = cancel.clone();
    let meeting = Arc::clone(&rig.meeting);
    let (entered, accepted) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let mut tx = Some(tx);
    let (done, ended) = mpsc::channel();
    let controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        StatusStub(move || {
            entered.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                if cancellation.is_cancelled() && meeting.count.lock().unwrap().0 == 2 {
                    return AdminOutcome::Unknown(Unknown::Cancelled);
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("cancellation and both supervisor stops must be in flight together");
        }),
    ));
    let request = AdminRequest {
        id: 1,
        origin: 1,
        op: AdminOp::Status,
        instance_id: A.into(),
        vault_path: Some(two().instances[0].vault_path.clone()),
    };
    let revision = controller.state().revision;
    let worker = thread::spawn(move || serve(controller, false, rx, |_| {}, done));
    tx.as_ref()
        .unwrap()
        .send(Op::Admin(request, revision))
        .unwrap();
    accepted.recv_timeout(Duration::from_secs(2)).unwrap();
    close_operations(&cancel, &mut tx);
    let supervisors = rig.manager.begin_quit();
    let until = Instant::now() + Duration::from_secs(2);
    let report = await_quit(
        || finish_all(supervisors, until),
        &ended,
        Duration::from_secs(2),
    );
    worker.join().unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert!(!rig.meeting.missed.load(Ordering::SeqCst));
}

#[test]
fn a_changed_name_port_or_host_list_needs_a_restart_and_restarts_nothing() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    for change in 0..4 {
        let mut edited = two();
        match change {
            0 => edited.instances[0].name = "Personal 2".into(),
            1 => edited.instances[0].listen_port = 9100,
            2 => edited.instances[0].allow_hosts = vec!["a.example:443".into()],
            _ => edited.instances[0].description = Some("described".into()),
        }
        let changes = rig.manager.apply(&edited);
        assert_eq!(
            changes,
            [Change::Updated(A.into()), Change::Updated(B.into())]
        );
        let a = status_of(&rig.manager, A);
        assert!(a.restart_needed, "{change}");
        assert_eq!(a.saved, edited.instances[0], "the saved settings are shown");
        assert_eq!(
            a.snapshot.port,
            Some(8765),
            "the running one keeps what it started with"
        );
        assert!(!status_of(&rig.manager, B).restart_needed);
        rig.manager.apply(&two());
        assert!(
            !status_of(&rig.manager, A).restart_needed,
            "back as it runs"
        );
    }
    // A restart by the user applies the saved settings.
    let mut edited = two();
    edited.instances[0].listen_port = 9100;
    rig.manager.apply(&edited);
    rig.manager.restart(A).unwrap();
    rig.until("A on the new port", |m| {
        status_of(m, A).snapshot.port == Some(9100) && is(m, A, ServerState::Running)
    });
    assert!(!status_of(&rig.manager, A).restart_needed);
    assert_eq!(rig.launches_of(B).len(), 1);
    // The auto-start flag is never a reason to restart, start or stop.
    let mut flag = edited.clone();
    flag.instances[1].server_autostart = false;
    rig.manager.apply(&flag);
    assert!(!status_of(&rig.manager, B).restart_needed);
    rig.settle(100);
    assert!(is(&rig.manager, B, ServerState::Running));
    assert_eq!(rig.launches_of(B).len(), 1);
}

fn applied_of(manager: &InstanceManager, id: &str) -> AppliedSettings {
    status_of(manager, id).applied
}

/// Waits (without taking any report) until `count` starts of `id` have been committed and resumed.
fn wait_resumed(rig: &Rig, id: &str, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.resumed_of(id) < count {
        assert!(Instant::now() < deadline, "{id}: {count} resumes");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Every report waiting for the manager, taken now (the tests decide when reports arrive).
fn deliver(rig: &mut Rig) -> Vec<Report> {
    let mut taken = Vec::new();
    while let Ok(report) = rig.reports.try_recv() {
        rig.manager
            .on_snapshot(&report.0, report.1, report.2.clone());
        taken.push(report);
    }
    taken
}

#[test]
fn what_a_server_was_started_with_is_kept_apart_from_the_saved_settings() {
    let mut rig = rig();
    rig.manager.apply(&two());
    // Never started: nothing applied.
    assert_eq!(applied_of(&rig.manager, A), AppliedSettings::NotRunning);
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    assert_eq!(
        applied_of(&rig.manager, A),
        AppliedSettings::Confirmed(two().instances[0].clone())
    );
    // The file changes: the saved settings follow it, the applied ones stay what the server has.
    let mut edited = two();
    edited.instances[0].listen_port = 9100;
    edited.instances[0].name = "Personal 2".into();
    rig.manager.apply(&edited);
    let a = status_of(&rig.manager, A);
    assert_eq!(a.saved, edited.instances[0]);
    assert_eq!(
        a.applied,
        AppliedSettings::Confirmed(two().instances[0].clone())
    );
    assert!(a.restart_needed);
    // A restart applies the saved settings.
    rig.manager.restart(A).unwrap();
    rig.until("A on the new port", |m| {
        status_of(m, A).snapshot.port == Some(9100) && is(m, A, ServerState::Running)
    });
    assert_eq!(
        applied_of(&rig.manager, A),
        AppliedSettings::Confirmed(edited.instances[0].clone())
    );
    assert_eq!(
        applied_of(&rig.manager, B),
        AppliedSettings::Confirmed(two().instances[1].clone())
    );
}

/// Review round 1 (S2C3-01, 11.1): start 1 runs config 1; the file says config 2; start 2 is
/// committed (and resumed) while the manager still holds start 1's "running" report. What runs is
/// then not confirmed: start 2's record is never joined with start 1's report, and nothing is said
/// to need a restart or to have other hosts. Once start 2's own report comes, config 2 is confirmed.
/// The order is decided by the test: reports reach the manager only when it delivers them.
#[test]
fn a_report_of_one_start_is_never_joined_with_the_record_of_another() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let first = status_of(&rig.manager, A)
        .snapshot
        .launch
        .expect("start 1's id");
    let mut config2 = two();
    config2.instances[0].listen_port = 9100;
    config2.instances[0].allow_hosts = vec!["mcp.example:443".into()];
    rig.manager.apply(&config2);
    let before = status_of(&rig.manager, A);
    assert!(
        before.restart_needed && before.hosts_changed,
        "start 1 vs config 2"
    );
    rig.manager.restart(A).unwrap();
    // Start 2 is committed and resumed; none of its reports has been taken.
    wait_resumed(&rig, A, 2);
    let mixed = status_of(&rig.manager, A);
    assert_eq!(mixed.snapshot.state, ServerState::Running);
    assert_eq!(mixed.snapshot.launch, Some(first), "still start 1's report");
    assert_eq!(mixed.applied, AppliedSettings::Unconfirmed);
    assert!(!mixed.restart_needed && !mixed.hosts_changed);
    // The menu says neither "applied" nor "changed".
    assert_eq!(
        crate::view::instance_note(crate::i18n::Lang::En, &mixed),
        crate::i18n::t(
            crate::i18n::Lang::En,
            crate::i18n::Key::NoteAppliedUnconfirmed
        )
    );
    // Start 2's own reports: config 2 is what runs.
    rig.until("start 2 running", |m| {
        let a = status_of(m, A);
        a.snapshot.state == ServerState::Running && a.snapshot.launch != Some(first)
    });
    let second = status_of(&rig.manager, A);
    let id = second.snapshot.launch.unwrap();
    assert_eq!(
        (id.incarnation, id.number),
        (first.incarnation, first.number + 1)
    );
    assert_eq!(
        second.applied,
        AppliedSettings::Confirmed(config2.instances[0].clone())
    );
    assert!(!second.restart_needed && !second.hosts_changed);
}

/// Delivers reports until one says `id` runs; returns its start's id and what was applied right
/// after that report was taken (before any later one).
fn deliver_until_running(rig: &mut Rig, id: &str) -> (LaunchId, AppliedSettings) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "{id} reported running");
        if let Ok((owner, incarnation, snapshot)) =
            rig.reports.recv_timeout(Duration::from_millis(20))
        {
            rig.manager
                .on_snapshot(&owner, incarnation, snapshot.clone());
            if owner == id && snapshot.state == ServerState::Running {
                let launch = snapshot.launch.expect("a running start has its id");
                return (launch, applied_of(&rig.manager, id));
            }
        }
    }
}

/// 11.2: a restart after a crash is another start (another id); a committed start whose resume
/// fails never counts as running, its settings are never shown as applied, and the next start that
/// runs is confirmed.
///
/// The order is the test's (review round 2, R2-03): the restart's launch waits inside (`Paused`)
/// until released, so it cannot be committed before start 1's "running" is taken, however late the
/// test thread runs; start 1's crash and the backoff are never raced against.
#[test]
fn a_crash_restart_is_another_start_and_a_failed_resume_is_never_running() {
    let mut rig = rig();
    rig.mode(A, Mode::Crash);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    // Start 1 read its mode once resumed; the restart after its crash will wait inside.
    wait_resumed(&rig, A, 1);
    rig.mode(A, Mode::Paused);
    let (first, applied) = deliver_until_running(&mut rig, A);
    assert_eq!(
        applied,
        AppliedSettings::Confirmed(two().instances[0].clone())
    );
    rig.wait_entered(A);
    rig.release();
    let (second, applied) = deliver_until_running(&mut rig, A);
    assert_eq!(
        applied,
        AppliedSettings::Confirmed(two().instances[0].clone())
    );
    assert_ne!(
        first, second,
        "the restart after the crash is another start"
    );
    assert_eq!(
        (second.incarnation, second.number),
        (first.incarnation, first.number + 1)
    );
    let running = [first, second];
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    // config 2, and a start whose resume fails: committed, never running.
    let mut config2 = two();
    config2.instances[0].listen_port = 9100;
    rig.manager.apply(&config2);
    rig.mode(A, Mode::ResumeFails);
    rig.manager.start(A).unwrap();
    rig.until("A failed to start", |m| {
        state_of(m, A) == ServerState::Error(ErrorKind::LaunchFailed)
    });
    let failed = status_of(&rig.manager, A);
    assert_eq!(failed.snapshot.launch, None);
    assert_eq!(failed.applied, AppliedSettings::NotRunning);
    assert!(!failed.restart_needed);
    // The next start runs, with its own id, and is confirmed.
    rig.mode(A, Mode::Serve);
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let up = status_of(&rig.manager, A);
    assert!(up.snapshot.launch.unwrap().number > running[1].number + 1);
    assert_eq!(
        up.applied,
        AppliedSettings::Confirmed(config2.instances[0].clone())
    );
}

/// 11.3: config 1 ran, stopped; config 2 starts. While it starts, the record of config 1 is never
/// shown as what runs (no "hosts changed", no "restart needed", never "the same"); a start withdrawn
/// before its commit leaves nothing applied either.
#[test]
fn while_a_start_is_in_progress_an_earlier_starts_settings_are_never_shown() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    assert_eq!(applied_of(&rig.manager, A), AppliedSettings::NotRunning);
    let mut config2 = two();
    config2.instances[0].allow_hosts = vec!["mcp.example:443".into()];
    config2.instances[0].listen_port = 9100;
    rig.manager.apply(&config2);
    rig.mode(A, Mode::Paused);
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    rig.until("A starting", |m| is(m, A, ServerState::Starting));
    let starting = status_of(&rig.manager, A);
    assert_eq!(starting.applied, AppliedSettings::Unconfirmed);
    assert!(!starting.hosts_changed && !starting.restart_needed);
    let lang = crate::i18n::Lang::En;
    assert_eq!(
        crate::view::instance_note(lang, &starting),
        crate::i18n::t(lang, crate::i18n::Key::NoteAppliedUnconfirmed)
    );
    // Withdrawn before its commit (a stop): nothing of it, nothing of config 1.
    rig.manager.stop(A).unwrap();
    rig.release();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    rig.settle(100);
    assert_eq!(rig.resumed_of(A), 1, "the withdrawn start never ran");
    assert_eq!(applied_of(&rig.manager, A), AppliedSettings::NotRunning);
    // A start that runs: config 2, confirmed.
    rig.mode(A, Mode::Serve);
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let up = status_of(&rig.manager, A);
    assert_eq!(
        up.applied,
        AppliedSettings::Confirmed(config2.instances[0].clone())
    );
    assert!(!up.hosts_changed && !up.restart_needed);
}

/// 11.4: removed and named again: another incarnation, whose starts are counted from 1 again; an
/// id of the old incarnation never confirms a record of the new one (the incarnation is part of
/// the id), and the old supervisor's late reports are not taken.
#[test]
fn an_instance_named_again_never_mixes_its_old_starts_with_its_new_ones() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let old = status_of(&rig.manager, A).snapshot.launch.unwrap();
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.until("old A stopped", |m| {
        m.statuses()
            .iter()
            .any(|s| s.id == A && s.snapshot.state == ServerState::Stopped)
    });
    let mut again = two();
    again.instances[0].listen_port = 9100;
    rig.manager.apply(&again);
    rig.until("old supervisor ended", |m| {
        status_of(m, A).previous == Previous::Ended
    });
    rig.manager.start(A).unwrap();
    rig.until("new A running", |m| is(m, A, ServerState::Running));
    let new = status_of(&rig.manager, A);
    let id = new.snapshot.launch.unwrap();
    assert_ne!(id.incarnation, old.incarnation);
    assert_eq!(
        id.number, old.number,
        "numbers are per incarnation: only the pair is unique"
    );
    assert_eq!(
        new.applied,
        AppliedSettings::Confirmed(again.instances[0].clone())
    );
    // A late report of the old supervisor is not taken.
    let mut late = new.snapshot.clone();
    late.seq += 100;
    late.launch = Some(old);
    assert!(!rig.manager.on_snapshot(A, old.incarnation, late));
    assert_eq!(status_of(&rig.manager, A).snapshot.launch, Some(id));
    let _ = deliver(&mut rig);
}

/// What runs is decided from the report and the record alone: the same start (incarnation and
/// number), reported running. Anything else is not confirmed, or nothing runs.
#[test]
fn only_the_very_start_reported_running_confirms_its_record() {
    let settings_of = instance(A, "Personal", 8765);
    let start = |incarnation, number| LaunchId {
        incarnation,
        number,
    };
    let report = |state: ServerState, launch: Option<LaunchId>| Snapshot {
        state,
        launch,
        ..Snapshot::initial()
    };
    let record = (start(3, 2), settings_of.clone());
    assert_eq!(
        applied_settings(
            &report(ServerState::Running, Some(start(3, 2))),
            Some(&record)
        ),
        AppliedSettings::Confirmed(settings_of.clone())
    );
    for other in [
        start(3, 1),
        start(3, 3),
        start(2, 2),
        start(4, 2),
        LaunchId::UNRECORDED,
    ] {
        assert_eq!(
            applied_settings(&report(ServerState::Running, Some(other)), Some(&record)),
            AppliedSettings::Unconfirmed,
            "{other:?}"
        );
    }
    assert_eq!(
        applied_settings(&report(ServerState::Running, None), Some(&record)),
        AppliedSettings::Unconfirmed
    );
    assert_eq!(
        applied_settings(&report(ServerState::Running, Some(start(3, 2))), None),
        AppliedSettings::Unconfirmed
    );
    for state in [ServerState::Starting, ServerState::Stopping] {
        assert_eq!(
            applied_settings(&report(state.clone(), Some(start(3, 2))), Some(&record)),
            AppliedSettings::Unconfirmed
        );
    }
    for state in [
        ServerState::Stopped,
        ServerState::Error(ErrorKind::LaunchFailed),
    ] {
        assert_eq!(
            applied_settings(&report(state.clone(), Some(start(3, 2))), Some(&record)),
            AppliedSettings::NotRunning
        );
    }
}

/// A commit issues the next number of its incarnation; past the last number the start is refused,
/// never given an id used before.
#[test]
fn a_start_past_the_last_number_is_refused_never_given_a_used_id() {
    let board: SharedBoard = Arc::default();
    lock(&board).slots.insert(
        7,
        Slot {
            instance: instance(A, "Personal", 8765),
            hold: None,
            retired: false,
            epoch: 0,
            applied: None,
            launches: u64::MAX - 1,
            predecessors: Vec::new(),
        },
    );
    let mut source = BoardSource {
        board: Arc::clone(&board),
        incarnation: 7,
        prepared: None,
    };
    let ticket = source.prepare().unwrap().ticket;
    assert_eq!(
        source.commit(ticket, &mut || {
            assert!(matches!(
                board.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            Ok(())
        }),
        Ok(LaunchId {
            incarnation: 7,
            number: u64::MAX
        })
    );
    let ticket = source.prepare().unwrap().ticket;
    assert_eq!(
        source.commit(ticket, &mut || Ok(())),
        Err(Discard::Refused(ErrorKind::LaunchFailed))
    );
    let board = lock(&board);
    assert_eq!(board.slots[&7].launches, u64::MAX);
    assert_eq!(board.slots[&7].applied.as_ref().unwrap().0.number, u64::MAX);
}

#[test]
fn persisted_intents_gate_manager_actions_and_survive_settings_changes() {
    let dir = deletions::tests::Dir::new();
    assert_eq!(
        deletions::add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    assert_eq!(
        deletions::add(&dir.0, C, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let mut rig = rig_in(&dir.0);
    let pending = Err(Refusal::DeletionBlocked(DeletionBlock::Pending));
    rig.manager.apply(&two());
    let first = status_of(&rig.manager, A).incarnation;
    assert_eq!(rig.manager.start(A), pending);
    assert_eq!(rig.manager.restart(A), pending);
    assert_eq!(
        rig.manager
            .start_all_targets()
            .iter()
            .map(|entry| entry.saved.id.as_str())
            .collect::<Vec<_>>(),
        vec![B]
    );
    assert_eq!(rig.manager.autostart(), vec![B]);
    rig.until("B running", |m| is(m, B, ServerState::Running));
    rig.manager.stop(B).unwrap();
    rig.until("B stopped", |m| is(m, B, ServerState::Stopped));
    assert_eq!(rig.manager.start_all(), vec![B]);

    let mut changed = moved(two(), 0, r"D:\Elsewhere\a.sqlite3");
    changed.instances[0].name = "Renamed".into();
    changed.instances[0].listen_port = 8768;
    rig.manager.apply(&changed);
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    assert_eq!(rig.manager.start(A), pending);
    rig.manager.load_failed("settings_invalid_json");
    assert_eq!(rig.manager.start(A), pending);
    rig.manager
        .apply(&settings(vec![two().instances[1].clone()]));
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::Removed));
    rig.manager.apply(&two());
    assert_ne!(status_of(&rig.manager, A).incarnation, first);
    assert_eq!(status_of(&rig.manager, A).hold, None);
    assert_eq!(rig.manager.start(A), pending);

    let mut with_orphan = two();
    with_orphan
        .instances
        .push(instance(C, "Former orphan", 8767));
    rig.manager.apply(&with_orphan);
    assert_eq!(rig.manager.start(C), pending);
    assert!(rig.launches_of(A).is_empty() && rig.launches_of(C).is_empty());
    assert!(finish_all(
        rig.manager.begin_quit(),
        Instant::now() + Duration::from_secs(5)
    ));
}

#[test]
fn a_deletion_intent_blocks_a_running_servers_restart_and_its_next_crash_recovery() {
    let dir = deletions::tests::Dir::new();
    let mut rig = rig_in(&dir.0);
    *rig.backoff.lock().unwrap() = Duration::from_millis(400);
    rig.mode(A, Mode::Crash);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    // The start is committed, so recording must leave the current process alone.
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let gate = rig.manager.deletion_gate();
    assert_eq!(gate.record(&dir.0, A), RecordOutcome::Recorded);
    assert!(is(&rig.manager, A, ServerState::Running));
    assert_eq!(
        rig.manager.restart(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
    rig.until("crash recovery refused by Board prepare", |m| {
        is(
            m,
            A,
            ServerState::Error(ErrorKind::DeletionBlocked(DeletionBlock::Pending)),
        )
    });
    assert_eq!(rig.launches_of(A).len(), 1);
    assert_eq!(rig.resumed_of(A), 1);
    rig.manager.stop(A).unwrap();
    rig.until("A error acknowledged", |m| is(m, A, ServerState::Stopped));
    assert!(finish_all(
        rig.manager.begin_quit(),
        Instant::now() + Duration::from_secs(5)
    ));
}

#[test]
fn intent_reservation_rejects_prepared_commit_while_persistence_is_in_flight() {
    let dir = deletions::tests::Dir::new();
    let mut rig = rig_in(&dir.0);
    rig.manager.apply(&two());
    rig.mode(A, Mode::Paused);
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    let gate = rig.manager.deletion_gate();
    let outcome = gate.record_with(A, |required| {
        assert_eq!(deletions::read(&dir.0), Ok(None));
        assert_eq!(
            rig.manager.start(A),
            Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
        );
        // The child already exists suspended. Its actual commit is attempted before the write.
        rig.release();
        rig.until("prepared launch refused at deletion commit check", |m| {
            let status = status_of(m, A);
            status.snapshot.state
                == ServerState::Error(ErrorKind::DeletionBlocked(DeletionBlock::Pending))
                || status.snapshot.state == ServerState::Running
        });
        assert_eq!(
            rig.resumed_of(A),
            0,
            "a prepared child resumed during persistence"
        );
        let status = status_of(&rig.manager, A);
        assert_eq!(
            status.snapshot.state,
            ServerState::Error(ErrorKind::DeletionBlocked(DeletionBlock::Pending))
        );
        assert_eq!(status.snapshot.launch, None);
        assert_eq!(
            status.snapshot.generation,
            crate::state::RunningGeneration::None
        );
        deletions::add(&dir.0, A, required)
    });
    assert_eq!(outcome, RecordOutcome::Recorded);
    assert!(deletions::read(&dir.0).unwrap().unwrap().contains(A));
}

#[test]
fn failed_and_unknown_intent_writes_keep_their_start_gates_and_allow_stop_and_quit() {
    let dir = deletions::tests::Dir::new();
    let mut rig = rig_in(&dir.0);
    rig.manager.apply(&two());
    rig.manager.start(B).unwrap();
    rig.until("B running", |m| is(m, B, ServerState::Running));
    let gate = rig.manager.deletion_gate();
    assert_eq!(
        gate.record_with(A, |_| Update {
            outcome: RecordOutcome::Failed,
            observed: Some(Pending::new()),
        }),
        RecordOutcome::Failed
    );
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
    assert!(!rig.manager.deletions_unavailable());
    assert!(is(&rig.manager, B, ServerState::Running));
    assert_eq!(
        gate.record_with(A, |_| Update {
            outcome: RecordOutcome::Unknown,
            observed: None,
        }),
        RecordOutcome::Unknown
    );
    assert!(rig.manager.deletions_unavailable());
    assert_eq!(gate.record(&dir.0, A), RecordOutcome::Unavailable);
    rig.manager.apply(&two());
    for id in [A, B] {
        assert_eq!(
            rig.manager.start(id),
            Err(Refusal::DeletionBlocked(DeletionBlock::Unavailable))
        );
        assert_eq!(
            rig.manager.restart(id),
            Err(Refusal::DeletionBlocked(DeletionBlock::Unavailable))
        );
    }
    assert!(rig.manager.start_all().is_empty());
    assert!(rig.manager.autostart().is_empty());
    assert!(is(&rig.manager, B, ServerState::Running));
    rig.manager.stop(B).unwrap();
    rig.until("B stopped", |m| is(m, B, ServerState::Stopped));
    assert!(finish_all(
        rig.manager.begin_quit(),
        Instant::now() + Duration::from_secs(5)
    ));
}

struct ForgetStub<F>(F);

impl<F: FnMut(&AdminRequest) -> AdminOutcome + Send> AdminRunner for ForgetStub<F> {
    fn run(&mut self, request: &AdminRequest) -> AdminOutcome {
        assert_eq!(request.op, AdminOp::Forget);
        (self.0)(request)
    }
}

fn forgotten(_: &AdminRequest) -> AdminOutcome {
    AdminOutcome::Answered(AdminResult::Forgotten {
        approval: ApprovalEffect::None,
    })
}

fn delete_request(rig: &Rig, id: &str, revision: u64, number: u64) -> DeleteRequest {
    DeleteRequest {
        forget: AdminRequest {
            id: number,
            origin: 1,
            op: AdminOp::Forget,
            instance_id: id.into(),
            vault_path: None,
        },
        revision,
        saved_target: status_of(&rig.manager, id).saved.vault_path,
        target: rig.manager.deletion_target(id).unwrap(),
        cancel: CancelToken::default(),
    }
}

fn deletion_fixture(dir: &Path, saved: &Settings) -> Rig {
    crate::settings::save(dir, saved).unwrap();
    let mut rig = rig_in(dir);
    rig.manager.apply(saved);
    rig
}

#[test]
fn token_read_is_refused_for_a_persistently_blocked_instance() {
    use crate::connect::TokenOutcome;

    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    let mut controller = crate::controller::tests::controller_at(&dir.0);
    let revision = controller.state().revision;
    let gate = rig.manager.deletion_gate();
    let request_for = |id: &str| AdminRequest {
        id: 1,
        origin: 1,
        op: AdminOp::Status,
        instance_id: id.into(),
        vault_path: Some(status_of(&rig.manager, id).saved.vault_path),
    };
    assert!(matches!(
        controller.read_token(&request_for(A), revision, &gate),
        TokenOutcome::Unavailable
    ));
    assert_eq!(gate.record(&dir.0, A), RecordOutcome::Recorded);
    assert!(matches!(
        controller.read_token(&request_for(A), revision, &gate),
        TokenOutcome::DeletionBlocked
    ));
    assert!(matches!(
        controller.read_token(&request_for(B), revision, &gate),
        TokenOutcome::Unavailable
    ));
}

#[test]
fn regeneration_requires_confirmed_stop_and_only_success_permits_restart() {
    use crate::connect::{RegenerationOutcome as Outcome, RegenerationRequest};
    use std::sync::atomic::AtomicUsize;

    const GENERATION: &str = "14835d3f-2432-4353-bd07-d25ee0efa139";
    struct Runner {
        outcome: Outcome,
        updates: Arc<AtomicUsize>,
        cancel_after_update: Option<CancelToken>,
    }
    impl AdminRunner for Runner {
        fn run(&mut self, _: &AdminRequest) -> AdminOutcome {
            AdminOutcome::Answered(AdminResult::Status(crate::admin::StatusReport {
                approval: crate::admin::Relation::ThisTarget,
                generation: Some(GENERATION.into()),
                mode: Some(crate::admin::VaultMode::Plain),
                target: crate::admin::TargetState::Present,
            }))
        }
        fn regenerate_token(&mut self, _: &AdminRequest, _: &str) -> Outcome {
            self.updates.fetch_add(1, Ordering::SeqCst);
            if let Some(cancel) = &self.cancel_after_update {
                cancel.cancel();
            }
            self.outcome
        }
    }

    for (mode, original_running, outcome, expected, restart, quit_after_update) in [
        (
            Mode::Unkillable,
            true,
            Outcome::Updated,
            Outcome::StopUnconfirmed,
            false,
            false,
        ),
        (
            Mode::Serve,
            true,
            Outcome::Unknown,
            Outcome::Unknown,
            false,
            false,
        ),
        (
            Mode::Serve,
            true,
            Outcome::Failed,
            Outcome::Failed,
            false,
            false,
        ),
        (
            Mode::Serve,
            true,
            Outcome::Rejected,
            Outcome::Rejected,
            false,
            false,
        ),
        (
            Mode::Serve,
            true,
            Outcome::Updated,
            Outcome::Updated,
            true,
            false,
        ),
        (
            Mode::Serve,
            true,
            Outcome::Updated,
            Outcome::Updated,
            false,
            true,
        ),
        (
            Mode::Serve,
            false,
            Outcome::Updated,
            Outcome::Updated,
            false,
            false,
        ),
    ] {
        let dir = deletions::tests::Dir::new();
        let mut rig = deletion_fixture(&dir.0, &two());
        rig.mode(A, mode);
        rig.manager.start(B).unwrap();
        if original_running {
            rig.manager.start(A).unwrap();
        }
        rig.until("servers reached their initial states", |m| {
            is(m, B, ServerState::Running)
                && is(
                    m,
                    A,
                    if original_running {
                        ServerState::Running
                    } else {
                        ServerState::Stopped
                    },
                )
        });
        let other_launch = status_of(&rig.manager, B).snapshot.launch;
        let saved = status_of(&rig.manager, A).saved;
        let target = rig
            .manager
            .begin_regeneration(A, &saved.vault_path)
            .unwrap();
        assert_eq!(rig.manager.start(A), Err(Refusal::RegeneratingToken));
        assert!(!rig.manager.start_all().iter().any(|id| id == A));
        let updates = Arc::new(AtomicUsize::new(0));
        let cancel = CancelToken::default();
        let mut controller =
            crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(Runner {
                outcome,
                updates: Arc::clone(&updates),
                cancel_after_update: quit_after_update.then(|| cancel.clone()),
            }));
        let revision = controller.state().revision;
        let completion = controller.regenerate_token(RegenerationRequest {
            request: AdminRequest {
                id: 1,
                origin: 1,
                op: AdminOp::Status,
                instance_id: A.into(),
                vault_path: Some(saved.vault_path),
            },
            revision,
            generation: GENERATION.into(),
            cancel,
            target,
        });
        assert_eq!(completion.outcome, expected);
        assert_eq!(completion.restart, restart, "{outcome:?}");
        assert_eq!(
            updates.load(Ordering::SeqCst),
            usize::from(expected != Outcome::StopUnconfirmed)
        );
        assert_eq!(status_of(&rig.manager, B).snapshot.launch, other_launch);
        drop(completion.target);
        if expected == Outcome::StopUnconfirmed {
            assert_eq!(rig.manager.start(A), Err(Refusal::RegeneratingToken));
        }
    }

    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    rig.mode(A, Mode::Meet);
    rig.meeting.count.lock().unwrap().1 = 2;
    rig.manager.start(A).unwrap();
    rig.until("A running before the quit race", |m| {
        is(m, A, ServerState::Running)
    });
    let saved = status_of(&rig.manager, A).saved;
    let target = rig
        .manager
        .begin_regeneration(A, &saved.vault_path)
        .unwrap();
    let updates = Arc::new(AtomicUsize::new(0));
    let mut controller =
        crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(Runner {
            outcome: Outcome::Updated,
            updates: Arc::clone(&updates),
            cancel_after_update: None,
        }));
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let worker = thread::spawn(move || {
        let revision = controller.state().revision;
        controller.regenerate_token(RegenerationRequest {
            request: AdminRequest {
                id: 1,
                origin: 1,
                op: AdminOp::Status,
                instance_id: A.into(),
                vault_path: Some(saved.vault_path),
            },
            revision,
            generation: GENERATION.into(),
            cancel: worker_cancel,
            target,
        })
    });
    let (count, timed_out) = rig
        .meeting
        .all_here
        .wait_timeout_while(
            rig.meeting.count.lock().unwrap(),
            Duration::from_secs(2),
            |(entered, _)| *entered == 0,
        )
        .unwrap();
    assert!(!timed_out.timed_out());
    drop(count);
    cancel.cancel();
    let supervisors = rig.manager.begin_quit();
    let completion = worker.join().unwrap();
    assert_eq!(completion.outcome, Outcome::NotStarted);
    assert!(!completion.restart);
    assert_eq!(updates.load(Ordering::SeqCst), 0);
    rig.meeting.count.lock().unwrap().1 = 1;
    rig.meeting.all_here.notify_all();
    assert!(finish_all(
        supervisors,
        Instant::now() + Duration::from_secs(2)
    ));
}

#[test]
fn regeneration_revokes_a_prepared_start_without_releasing_a_deletion_gate() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    let current = status_of(&rig.manager, A);
    let mut source = BoardSource {
        board: Arc::clone(&rig.manager.board),
        incarnation: current.incarnation,
        prepared: None,
    };
    let prepared = source.prepare().unwrap();
    let target = rig
        .manager
        .begin_regeneration(A, &current.saved.vault_path)
        .unwrap();
    let mut resumed = false;
    let result = source.commit(prepared.ticket, &mut || {
        resumed = true;
        Ok(())
    });
    assert!(matches!(result, Err(Discard::Superseded)) && !resumed);
    assert_eq!(
        rig.manager.deletion_gate().record(&dir.0, A),
        RecordOutcome::Recorded
    );
    drop(target);
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
}

#[test]
fn an_abandoned_regeneration_gate_recovers_only_after_child_exit_is_confirmed() {
    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |manager| is(manager, A, ServerState::Running));
    let saved = status_of(&rig.manager, A).saved;
    let mut target = rig
        .manager
        .begin_regeneration(A, &saved.vault_path)
        .unwrap();
    let current_tracker = rig
        .manager
        .entry(A)
        .unwrap()
        .supervisor
        .as_ref()
        .unwrap()
        .tracker();
    target.release = false; // Simulate the completed controller job whose stop receipt timed out.
    drop(target);
    let gate = lock(&rig.manager.board);
    let RegenerationGate::AwaitingExit { trackers, .. } = &gate.regenerating[A] else {
        panic!("the abandoned stop keeps an exit gate");
    };
    assert!(Arc::ptr_eq(&trackers[0], &current_tracker));
    drop(gate);
    assert_eq!(rig.manager.start(A), Err(Refusal::RegeneratingToken));
    assert_eq!(
        status_of(&rig.manager, A).regeneration,
        Some(RegenerationStatus::AwaitingExit)
    );
    rig.manager.stop(A).unwrap();
    rig.until("child exit confirmed", |manager| {
        manager
            .entry(A)
            .unwrap()
            .supervisor
            .as_ref()
            .unwrap()
            .tracker()
            .child_exit_confirmed()
    });
    assert_eq!(
        status_of(&rig.manager, A).regeneration,
        Some(RegenerationStatus::Recovered)
    );
    assert!(
        rig.manager.start(A).is_ok(),
        "a fresh explicit start is accepted"
    );
}

#[test]
fn regeneration_recovery_waits_for_the_predecessor_but_not_the_current_thread() {
    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |manager| is(manager, A, ServerState::Running));
    let current = rig
        .manager
        .entry(A)
        .unwrap()
        .supervisor
        .as_ref()
        .unwrap()
        .tracker();

    // A live, stopped supervisor with the same Instance ID models a predecessor whose thread has
    // not settled yet. It owns no child, while the current server below can exit independently.
    let predecessor =
        rig.manager
            .spawner
            .spawn(A, 10_000, Box::new(|| Ok(LaunchSpec { args: Vec::new() })));
    let previous = predecessor.tracker();
    assert!(previous.child_exit_confirmed());
    assert!(!previous.settled());
    let saved = status_of(&rig.manager, A).saved;
    let mut regeneration = rig
        .manager
        .begin_regeneration(A, &saved.vault_path)
        .unwrap();
    // The normal begin guard admits only already-settled predecessors. Inject a still-live prior
    // tracker at the target boundary to cover the late-unsettled interleaving under review.
    regeneration.target.predecessors.push(Arc::clone(&previous));
    regeneration.release = false;
    drop(regeneration);

    assert_eq!(rig.manager.start(A), Err(Refusal::RegeneratingToken));
    assert_eq!(
        status_of(&rig.manager, A).regeneration,
        Some(RegenerationStatus::AwaitingExit)
    );
    assert!(
        !current.child_exit_confirmed(),
        "the current child is still live"
    );

    rig.manager.stop(A).unwrap();
    rig.until("current child exit confirmed", |_| {
        current.child_exit_confirmed()
    });
    assert!(
        !current.settled(),
        "the current supervisor remains available"
    );
    assert!(!previous.settled(), "the predecessor has not settled");
    assert_eq!(
        status_of(&rig.manager, A).regeneration,
        Some(RegenerationStatus::AwaitingExit)
    );

    let launches = rig.launches_of(A).len();
    assert_eq!(
        rig.manager.deletion_gate().record(&dir.0, A),
        RecordOutcome::Recorded
    );
    assert_eq!(
        predecessor.finish_by(Instant::now() + Duration::from_secs(2)),
        Finish::Clean
    );
    assert!(previous.settled());
    assert!(
        !current.settled(),
        "recovery must not wait for the current thread to end"
    );
    assert_eq!(
        status_of(&rig.manager, A).regeneration,
        Some(RegenerationStatus::Recovered)
    );
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
    rig.settle(50);
    assert_eq!(
        rig.launches_of(A).len(),
        launches,
        "recovery never starts a server"
    );
}

#[test]
fn orphan_recovery_forgets_and_clears_only_the_confirmed_intent() {
    use crate::controller::{OrphanRecoveryOutcome, OrphanRecoveryRequest};

    let dir = deletions::tests::Dir::new();
    let saved = two();
    crate::settings::save(&dir.0, &saved).unwrap();
    assert_eq!(
        deletions::add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    assert_eq!(
        deletions::add(&dir.0, C, &[A.to_owned()].into()).outcome,
        RecordOutcome::Recorded
    );
    let mut rig = rig_in(&dir.0);
    rig.manager.apply(&saved);
    assert_eq!(rig.manager.orphan_intents(), vec![C.to_owned()]);
    let target = rig.manager.begin_orphan_recovery(C).unwrap();
    assert!(rig.manager.begin_orphan_recovery(C).is_none());
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        ForgetStub(|request: &AdminRequest| {
            assert_eq!(request.op, AdminOp::Forget);
            assert_eq!(request.instance_id, C);
            forgotten(request)
        }),
    ));
    let revision = controller.state().revision;
    controller.recover_orphan(OrphanRecoveryRequest {
        forget: AdminRequest {
            id: 1,
            origin: 7,
            op: AdminOp::Forget,
            instance_id: C.into(),
            vault_path: None,
        },
        revision,
        target,
        cancel: CancelToken::default(),
    });
    assert_eq!(
        controller.state().orphan_recovery.unwrap().outcome,
        OrphanRecoveryOutcome::Done
    );
    assert_eq!(intents(&dir.0), [A.to_owned()].into());
    assert_eq!(crate::settings::load(&dir.0).unwrap(), saved);
    assert!(rig.manager.orphan_intents().is_empty());
}

#[test]
fn orphan_recovery_rejects_a_stale_displayed_id_without_retargeting() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &settings(Vec::new()));
    let gate = rig.manager.deletion_gate();
    assert_eq!(gate.record(&dir.0, A), RecordOutcome::Recorded);
    assert_eq!(gate.record(&dir.0, B), RecordOutcome::Recorded);
    assert_eq!(
        rig.manager.orphan_intents(),
        vec![A.to_owned(), B.to_owned()]
    );

    // The user still has A's old summary visible, but A disappears before the click is handled.
    assert_eq!(gate.clear_completed(A), RecordOutcome::Recorded);
    assert_eq!(rig.manager.orphan_intents(), vec![B.to_owned()]);
    assert!(rig.manager.begin_orphan_recovery(A).is_none());
    assert_eq!(
        rig.manager.orphan_intents(),
        vec![B.to_owned()],
        "A was not replaced by B"
    );
    assert!(rig.manager.begin_orphan_recovery(B).is_some());
}

#[test]
fn orphan_recovery_keeps_intent_when_forget_is_unknown() {
    use crate::admin::Unknown;
    use crate::controller::{OrphanRecoveryOutcome, OrphanRecoveryRequest};

    let dir = deletions::tests::Dir::new();
    crate::settings::save(&dir.0, &Settings::default()).unwrap();
    assert_eq!(
        deletions::add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let mut rig = rig_in(&dir.0);
    rig.manager.apply(&Settings::default());
    let target = rig.manager.begin_orphan_recovery(A).unwrap();
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        ForgetStub(|_request: &AdminRequest| AdminOutcome::Unknown(Unknown::TimedOut)),
    ));
    let revision = controller.state().revision;
    controller.recover_orphan(OrphanRecoveryRequest {
        forget: AdminRequest {
            id: 1,
            origin: 8,
            op: AdminOp::Forget,
            instance_id: A.into(),
            vault_path: None,
        },
        revision,
        target,
        cancel: CancelToken::default(),
    });
    assert_eq!(
        controller.state().orphan_recovery.unwrap().outcome,
        OrphanRecoveryOutcome::Forget
    );
    assert_eq!(intents(&dir.0), [A.to_owned()].into());
}

#[test]
fn orphan_detection_fails_closed_when_settings_become_unusable() {
    let dir = deletions::tests::Dir::new();
    assert_eq!(
        deletions::add(&dir.0, A, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let mut rig = rig_in(&dir.0);
    rig.manager.apply(&Settings::default());
    assert_eq!(rig.manager.orphan_intents(), vec![A.to_owned()]);
    rig.manager.load_failed("settings_invalid_json");
    assert!(rig.manager.orphan_intents().is_empty());
    assert!(rig.manager.begin_orphan_recovery(A).is_none());
}

#[test]
fn orphan_recovery_waits_for_a_retired_server_exit_before_forget() {
    use crate::controller::{OrphanRecoveryOutcome, OrphanRecoveryRequest};
    use std::sync::atomic::AtomicUsize;
    let dir = deletions::tests::Dir::new();
    let mut saved = two();
    crate::settings::save(&dir.0, &saved).unwrap();
    let mut rig = rig_in(&dir.0);
    rig.mode(A, Mode::Unkillable);
    rig.manager.apply(&saved);
    rig.manager.start(A).unwrap();
    rig.until("A running", |manager| is(manager, A, ServerState::Running));
    assert_eq!(
        rig.manager.deletion_gate().record(&dir.0, A),
        RecordOutcome::Recorded
    );
    saved.instances.retain(|instance| instance.id != A);
    crate::settings::save(&dir.0, &saved).unwrap();
    rig.manager.apply(&saved);
    let target = rig.manager.begin_orphan_recovery(A).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new({
        let calls = Arc::clone(&calls);
        ForgetStub(move |request: &AdminRequest| {
            calls.fetch_add(1, Ordering::SeqCst);
            forgotten(request)
        })
    }));
    let revision = controller.state().revision;
    controller.recover_orphan(OrphanRecoveryRequest {
        forget: AdminRequest {
            id: 1,
            origin: 9,
            op: AdminOp::Forget,
            instance_id: A.into(),
            vault_path: None,
        },
        revision,
        target,
        cancel: CancelToken::default(),
    });
    assert_eq!(
        controller.state().orphan_recovery.unwrap().outcome,
        OrphanRecoveryOutcome::ExitUnconfirmed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(intents(&dir.0), [A.to_owned()].into());
    assert_eq!(crate::settings::load(&dir.0).unwrap(), saved);
    assert!(!finish_all(
        rig.manager.begin_quit(),
        Instant::now() + Duration::from_secs(2)
    ));
}

#[test]
fn regeneration_retains_confirmed_stop_when_settings_change_before_host_operation() {
    use crate::connect::{RegenerationOutcome as Outcome, RegenerationRequest};
    use std::sync::atomic::AtomicUsize;

    const GENERATION: &str = "14835d3f-2432-4353-bd07-d25ee0efa139";
    struct Runner(Arc<AtomicUsize>);
    impl AdminRunner for Runner {
        fn run(&mut self, _: &AdminRequest) -> AdminOutcome {
            AdminOutcome::Answered(AdminResult::Status(crate::admin::StatusReport {
                approval: crate::admin::Relation::ThisTarget,
                generation: Some(GENERATION.into()),
                mode: Some(crate::admin::VaultMode::Plain),
                target: crate::admin::TargetState::Present,
            }))
        }
        fn regenerate_token(&mut self, _: &AdminRequest, _: &str) -> Outcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            Outcome::Updated
        }
    }

    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    rig.mode(A, Mode::Meet);
    rig.manager.start(A).unwrap();
    rig.until("A running", |manager| is(manager, A, ServerState::Running));
    rig.meeting.count.lock().unwrap().1 = 2;
    let saved = status_of(&rig.manager, A).saved;
    let target = rig
        .manager
        .begin_regeneration(A, &saved.vault_path)
        .unwrap();
    let updates = Arc::new(AtomicUsize::new(0));
    let mut controller = crate::controller::tests::controller_at(&dir.0)
        .with_admin(Box::new(Runner(Arc::clone(&updates))));
    let revision = controller.state().revision;
    let cancel = CancelToken::default();
    let worker = thread::spawn(move || {
        controller.regenerate_token(RegenerationRequest {
            request: AdminRequest {
                id: 1,
                origin: 1,
                op: AdminOp::Status,
                instance_id: A.into(),
                vault_path: Some(saved.vault_path),
            },
            revision,
            generation: GENERATION.into(),
            cancel,
            target,
        })
    });
    let (count, timed_out) = rig
        .meeting
        .all_here
        .wait_timeout_while(
            rig.meeting.count.lock().unwrap(),
            Duration::from_secs(2),
            |(entered, _)| *entered == 0,
        )
        .unwrap();
    assert!(!timed_out.timed_out());
    drop(count);
    let mut changed = two();
    changed.autostart = false;
    crate::settings::save(&dir.0, &changed).unwrap();
    rig.meeting.count.lock().unwrap().1 = 1;
    rig.meeting.all_here.notify_all();
    let completion = worker.join().unwrap();
    assert_eq!(completion.outcome, Outcome::NotStarted);
    assert!(completion.was_running);
    assert!(!completion.restart);
    assert_eq!(updates.load(Ordering::SeqCst), 0);
    drop(completion.target);
    rig.until("A stopped", |manager| is(manager, A, ServerState::Stopped));
}
fn intents(dir: &Path) -> Pending {
    deletions::read(dir).unwrap().unwrap_or_default()
}

#[test]
fn deletion_orders_confirmed_steps_and_preserves_other_instances_sharing_the_vault() {
    let dir = deletions::tests::Dir::new();
    let vault = dir.0.join("synthetic.sqlite3");
    std::fs::write(&vault, b"saved data").unwrap();
    let mut saved = two();
    saved.autostart = false;
    for instance in &mut saved.instances {
        instance.vault_path = vault.to_string_lossy().into_owned();
    }
    assert_eq!(
        deletions::add(&dir.0, C, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let mut rig = deletion_fixture(&dir.0, &saved);
    rig.manager.start_all();
    rig.until("both running", |manager| {
        is(manager, A, ServerState::Running) && is(manager, B, ServerState::Running)
    });
    let app = dir.0.clone();
    let tracker = |id| {
        rig.manager
            .entry(id)
            .unwrap()
            .supervisor
            .as_ref()
            .unwrap()
            .tracker()
    };
    let (a, b) = (tracker(A), tracker(B));
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        ForgetStub(move |request: &AdminRequest| {
            assert_eq!(request.instance_id, A);
            assert_eq!(intents(&app), [A.to_owned(), C.to_owned()].into());
            assert!(
                a.child_exit_confirmed(),
                "the server still owns a child at forget"
            );
            assert!(
                !b.child_exit_confirmed(),
                "deletion stopped the other instance"
            );
            assert!(crate::settings::load(&app).unwrap().instance(A).is_some());
            forgotten(request)
        }),
    ));
    controller.delete_instance(delete_request(&rig, A, controller.state().revision, 1));
    let state = controller.state();
    assert_eq!(state.deletion.unwrap().outcome, DeleteOutcome::Done);
    let mut expected = saved.clone();
    expected.instances.remove(0);
    assert_eq!(crate::settings::load(&dir.0).unwrap(), expected);
    assert_eq!(intents(&dir.0), [C.to_owned()].into());
    assert_eq!(std::fs::read(vault).unwrap(), b"saved data");
    rig.manager.apply(&expected);
    rig.manager.apply(&saved);
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
    // A completed clear must not make the next deletion's disk basis require A.
    controller = controller.with_admin(Box::new(ForgetStub(forgotten)));
    controller.delete_instance(delete_request(&rig, B, controller.state().revision, 2));
    assert_eq!(
        controller.state().deletion.unwrap().outcome,
        DeleteOutcome::Done
    );
    assert_eq!(intents(&dir.0), [C.to_owned()].into());
}

#[test]
fn deletion_does_not_stop_or_forget_when_the_intent_write_is_unconfirmed() {
    let dir = deletions::tests::Dir::new();
    let mut rig = deletion_fixture(&dir.0, &two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |manager| is(manager, A, ServerState::Running));
    let mut controller =
        crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(ForgetStub(forgotten)));
    let request = delete_request(&rig, A, controller.state().revision, 1);
    std::fs::write(dir.0.join("tray-deletions.json"), b"{").unwrap();
    controller.delete_instance(request);
    let tracker = rig
        .manager
        .entry(A)
        .unwrap()
        .supervisor
        .as_ref()
        .unwrap()
        .tracker();
    assert!(
        !tracker.child_exit_confirmed(),
        "an unconfirmed intent allowed the stop"
    );
    let state = controller.state();
    assert_eq!(
        state.deletion.unwrap().outcome,
        DeleteOutcome::Intent(RecordOutcome::Unavailable)
    );
    assert!(matches!(
        state.admin.unwrap().outcome,
        AdminOutcome::NotStarted(_)
    ));
    assert_eq!(crate::settings::load(&dir.0).unwrap(), two());
}

#[test]
fn deletion_cannot_forget_while_current_or_previous_child_exit_is_unconfirmed() {
    for previous in [false, true] {
        let dir = deletions::tests::Dir::new();
        let mut rig = deletion_fixture(&dir.0, &two());
        rig.mode(A, Mode::Unkillable);
        rig.manager.start(A).unwrap();
        rig.until("A running", |manager| is(manager, A, ServerState::Running));
        if previous {
            rig.manager
                .apply(&settings(vec![two().instances[1].clone()]));
            rig.manager.apply(&two());
        }
        let mut controller = crate::controller::tests::controller_at(&dir.0)
            .with_admin(Box::new(ForgetStub(forgotten)));
        controller.delete_instance(delete_request(&rig, A, controller.state().revision, 1));
        let state = controller.state();
        assert!(
            matches!(state.admin.unwrap().outcome, AdminOutcome::NotStarted(_)),
            "an unconfirmed child allowed forget (previous={previous})"
        );
        assert_eq!(
            state.deletion.unwrap().outcome,
            DeleteOutcome::Stop(DeletionStopError::Unconfirmed)
        );
        assert_eq!(crate::settings::load(&dir.0).unwrap(), two());
        assert!(intents(&dir.0).contains(A));
    }
}

#[test]
fn deletion_waits_for_a_prepared_child_and_then_rejects_its_resume() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    rig.mode(A, Mode::Paused);
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    let mut controller =
        crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(ForgetStub(forgotten)));
    let request = delete_request(&rig, A, controller.state().revision, 1);
    thread::scope(|scope| {
        let release = rig.release.clone();
        let path = &dir.0;
        let waiter = scope.spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !intents(path).contains(A) {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            release.send(()).unwrap();
        });
        controller.delete_instance(request);
        waiter.join().unwrap();
    });
    assert_eq!(rig.resumed_of(A), 0);
    assert_eq!(
        controller.state().deletion.unwrap().outcome,
        DeleteOutcome::Done
    );
}

#[test]
fn deletion_retains_settings_and_intent_after_partial_or_unknown_forget_until_explicit_retry() {
    for response in [
        AdminOutcome::Answered(AdminResult::Partial {
            code: "partial".into(),
            effects: Effects {
                approval: ApprovalEffect::Removed,
                credentials: None,
                instance_dir: Some(DirectoryEffect::Unknown),
            },
        }),
        AdminOutcome::Unknown(Unknown::Mismatch),
    ] {
        let dir = deletions::tests::Dir::new();
        let rig = deletion_fixture(&dir.0, &two());
        let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
            ForgetStub(move |_: &AdminRequest| response.clone()),
        ));
        controller.delete_instance(delete_request(&rig, A, controller.state().revision, 1));
        assert!(
            crate::settings::load(&dir.0).unwrap().instance(A).is_some(),
            "unconfirmed forget allowed settings removal"
        );
        assert_eq!(
            controller.state().deletion.unwrap().outcome,
            DeleteOutcome::Forget
        );
        assert!(intents(&dir.0).contains(A));
        // Simulate a new Tray with the intent and an already-stopped server. It starts no
        // deletion on its own and preserves A until the explicit retried request succeeds.
        drop(rig);
        let mut restarted = rig_in(&dir.0);
        restarted.manager.apply(&two());
        assert_eq!(restarted.manager.autostart(), vec![B]);
        assert!(intents(&dir.0).contains(A));
        controller = crate::controller::tests::controller_at(&dir.0)
            .with_admin(Box::new(ForgetStub(forgotten)));
        controller.delete_instance(delete_request(
            &restarted,
            A,
            controller.state().revision,
            2,
        ));
        assert_eq!(
            controller.state().deletion.unwrap().outcome,
            DeleteOutcome::Done
        );
    }
}

#[test]
fn deletion_does_not_clear_intent_on_save_conflict_even_when_id_is_already_absent() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    let app = dir.0.clone();
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        ForgetStub(move |request: &AdminRequest| {
            // An external editor happened to make the same change, before our save.
            crate::settings::save(&app, &settings(vec![two().instances[1].clone()])).unwrap();
            forgotten(request)
        }),
    ));
    controller.delete_instance(delete_request(&rig, A, controller.state().revision, 1));
    assert!(
        intents(&dir.0).contains(A),
        "a conflicting settings save allowed clearing the intent"
    );
    assert_eq!(
        controller.state().deletion.unwrap().outcome,
        DeleteOutcome::Save(SaveOutcome::Conflict(crate::settings::Conflict::Changed))
    );
    let mut restarted = rig_in(&dir.0);
    restarted
        .manager
        .apply(&crate::settings::load(&dir.0).unwrap());
    assert!(
        intents(&dir.0).contains(A),
        "startup cleared an orphan intent"
    );
    restarted.manager.apply(&two());
    assert_eq!(
        restarted.manager.start(A),
        Err(Refusal::DeletionBlocked(DeletionBlock::Pending))
    );
}

#[test]
fn deletion_reports_saved_settings_without_claiming_success_if_the_intent_clear_fails() {
    let dir = deletions::tests::Dir::new();
    assert_eq!(
        deletions::add(&dir.0, C, &Pending::new()).outcome,
        RecordOutcome::Recorded
    );
    let rig = deletion_fixture(&dir.0, &two());
    let app = dir.0.clone();
    let held = Arc::new(Mutex::new(None));
    let holder = held.clone();
    let mut controller = crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(
        ForgetStub(move |request: &AdminRequest| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(app.join("tray-deletions.lock"))
                .unwrap();
            file.try_lock().unwrap();
            *holder.lock().unwrap() = Some(file);
            forgotten(request)
        }),
    ));
    controller.delete_instance(delete_request(&rig, A, controller.state().revision, 1));
    let report = controller.state().deletion.unwrap();
    assert_eq!(
        report.outcome,
        DeleteOutcome::IntentClear(RecordOutcome::Busy)
    );
    assert!(report.outcome.settings_removed());
    assert!(crate::settings::load(&dir.0).unwrap().instance(A).is_none());
    assert_eq!(intents(&dir.0), [A.to_owned(), C.to_owned()].into());
}

#[test]
fn quit_after_forget_keeps_the_intent_and_refuses_to_start_the_save_stage() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    let mut controller = crate::controller::tests::controller_at(&dir.0);
    let request = delete_request(&rig, A, controller.state().revision, 1);
    let cancel = request.cancel.clone();
    crate::controller::tests::BEFORE_SAVE
        .with(|hook| hook.set(Some(Box::new(move || cancel.cancel()))));
    controller = controller.with_admin(Box::new(ForgetStub(forgotten)));
    controller.delete_instance(request);
    let state = controller.state();
    assert_eq!(state.deletion.unwrap().outcome, DeleteOutcome::Cancelled);
    assert!(matches!(
        state.admin.unwrap().outcome,
        AdminOutcome::Answered(AdminResult::Forgotten { .. })
    ));
    assert_eq!(crate::settings::load(&dir.0).unwrap(), two());
    assert!(intents(&dir.0).contains(A));
}

#[test]
fn deletion_rechecks_the_confirmed_revision_and_exact_saved_target() {
    let dir = deletions::tests::Dir::new();
    let rig = deletion_fixture(&dir.0, &two());
    let mut controller =
        crate::controller::tests::controller_at(&dir.0).with_admin(Box::new(ForgetStub(forgotten)));
    let revision = controller.state().revision;
    let old = delete_request(&rig, A, revision - 1, 1);
    let mut moved = delete_request(&rig, A, revision, 2);
    moved.saved_target = r"C:\Other\elsewhere.sqlite3".into();
    for request in [old, moved] {
        controller.delete_instance(request);
        let state = controller.state();
        assert_eq!(
            state.deletion.unwrap().outcome,
            DeleteOutcome::SettingsChanged
        );
        assert!(matches!(
            state.admin.unwrap().outcome,
            AdminOutcome::NotStarted(_)
        ));
        assert_eq!(crate::settings::load(&dir.0).unwrap(), two());
        assert_eq!(deletions::read(&dir.0), Ok(None));
    }
}

#[test]
fn a_changed_target_stops_the_old_server_and_starts_nothing_until_it_is_settled() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let mut moved = two();
    moved.instances[0].vault_path = r"D:\Elsewhere\other.sqlite3".into();
    let changes = rig.manager.apply(&moved);
    assert_eq!(
        changes,
        [Change::TargetHeld(A.into()), Change::Updated(B.into())]
    );
    rig.until("A's server stopped", |m| is(m, A, ServerState::Stopped));
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    // No way to start it: a click, a restart, Start All. B is not affected.
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::Held(Hold::TargetChanged))
    );
    assert_eq!(
        rig.manager.restart(A),
        Err(Refusal::Held(Hold::TargetChanged))
    );
    assert!(!rig.manager.start_all().contains(&A.to_owned()));
    assert!(rig.manager.autostart().iter().all(|id| id != A));
    rig.settle(150);
    assert_eq!(
        rig.launches_of(A).len(),
        1,
        "never launched on the new target"
    );
    assert!(rig
        .launches_of(A)
        .iter()
        .flatten()
        .all(|arg| !arg.contains("Elsewhere")));
    assert!(is(&rig.manager, B, ServerState::Running));
    // Edited again to yet another target: still held. Stopping is still allowed.
    moved.instances[0].vault_path = r"E:\Third\v.sqlite3".into();
    rig.manager.apply(&moved);
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    assert!(rig.manager.stop(A).is_ok());
    // Back to the target it was known by (even written differently): released, not started.
    let mut back = two();
    back.instances[0].vault_path = back.instances[0].vault_path.to_uppercase();
    let changes = rig.manager.apply(&back);
    assert_eq!(changes[0], Change::TargetRestored(A.into()));
    assert_eq!(status_of(&rig.manager, A).hold, None);
    rig.settle(50);
    assert!(is(&rig.manager, A, ServerState::Stopped));
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
}

#[test]
fn a_start_that_reaches_a_held_instances_supervisor_anyway_launches_nothing() {
    // The manager refuses to send it; this is the second layer: a command that reaches the
    // supervisor all the same (queued before the hold, or sent by anything but the manager) asks
    // the source, and the source refuses a held instance.
    let mut rig = rig();
    rig.manager.apply(&two());
    let mut moved = two();
    moved.instances[0].vault_path = r"D:\Elsewhere\v.sqlite3".into();
    rig.manager.apply(&moved);
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    let entry = rig
        .manager
        .entries
        .iter()
        .find(|e| e.saved.id == A)
        .unwrap();
    let supervisor = entry.supervisor.as_ref().unwrap();
    supervisor.send(Command::Start);
    supervisor.send(Command::Restart);
    rig.until("A refused as held", |m| {
        is(
            m,
            A,
            ServerState::Error(ErrorKind::Held("instance_target_changed".into())),
        )
    });
    rig.settle(150);
    assert!(rig.launches_of(A).is_empty(), "nothing was launched");
}

#[test]
fn a_restart_that_was_on_its_way_when_the_target_changed_starts_nothing() {
    // The source a supervisor asks at every start (a click, a restart, a crash restart) refuses a
    // held instance itself: the hold does not depend on the menu being up to date.
    let mut rig = rig();
    rig.mode(A, Mode::Crash);
    rig.manager
        .apply(&settings(vec![instance(A, "Crashing", 9001)]));
    rig.manager.start(A).unwrap();
    rig.until("A crashed once", |m| {
        matches!(
            state_of(m, A),
            ServerState::Error(ErrorKind::Crashed { .. })
        ) || matches!(state_of(m, A), ServerState::Error(ErrorKind::CrashLoop))
    });
    let mut moved = settings(vec![instance(A, "Crashing", 9001)]);
    moved.instances[0].vault_path = r"D:\Elsewhere\v.sqlite3".into();
    rig.manager.apply(&moved);
    rig.settle(300);
    assert!(rig
        .launches_of(A)
        .iter()
        .flatten()
        .all(|arg| !arg.contains("Elsewhere")));
}

#[test]
fn a_removed_instance_is_stopped_kept_listed_and_never_started_again_in_its_old_form() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    let changes = rig
        .manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    assert_eq!(
        changes,
        [Change::Updated(B.into()), Change::Removed(A.into())]
    );
    rig.until("A's server stopped by its retiring supervisor", |m| {
        is(m, A, ServerState::Stopped)
    });
    let a = status_of(&rig.manager, A);
    assert_eq!(
        a.hold,
        Some(Hold::Removed),
        "listed as removed, not forgotten"
    );
    assert_eq!(a.snapshot.last_exit, Some(LastExit::Graceful));
    assert_eq!(rig.manager.start(A), Err(Refusal::Held(Hold::Removed)));
    assert_eq!(rig.manager.stop(A), Err(Refusal::Held(Hold::Removed)));
    assert_eq!(rig.manager.start_all(), Vec::<String>::new());
    assert!(is(&rig.manager, B, ServerState::Running));
    // Removed instances come after the configured ones.
    let order: Vec<String> = rig.manager.statuses().into_iter().map(|s| s.id).collect();
    assert_eq!(order, [B.to_owned(), A.to_owned()]);
    // Named again with another target: a new supervisor, and held.
    let mut moved = two();
    moved.instances[0].vault_path = r"D:\Other\v.sqlite3".into();
    assert_eq!(rig.manager.apply(&moved)[0], Change::Readded(A.into()));
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::Held(Hold::TargetChanged))
    );
}

#[test]
fn a_new_instance_is_managed_but_not_started_by_a_reload() {
    let mut rig = rig();
    rig.manager
        .apply(&settings(vec![instance(A, "Personal", 8765)]));
    rig.manager.autostart();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let changes = rig.manager.apply(&two());
    assert_eq!(
        changes,
        [Change::Updated(A.into()), Change::Added(B.into())]
    );
    rig.settle(100);
    assert!(
        rig.launches_of(B).is_empty(),
        "not even with server_autostart on"
    );
    assert!(is(&rig.manager, B, ServerState::Stopped));
    // Started by the user, it is the server that decides on the approval.
    rig.mode(B, Mode::Refuse);
    rig.manager.start(B).unwrap();
    rig.until("B refused", |m| {
        matches!(
            state_of(m, B),
            ServerState::Error(ErrorKind::VaultRefused(_))
        )
    });
    assert!(is(&rig.manager, A, ServerState::Running));
}

#[test]
fn an_unusable_file_changes_no_instance_and_starts_nothing_until_a_valid_one() {
    let mut rig = rig();
    rig.mode(A, Mode::Crash);
    rig.manager.apply(&two());
    rig.manager.start(B).unwrap();
    rig.until("B running", |m| is(m, B, ServerState::Running));
    let layout = rig.manager.layout();
    rig.manager.load_failed("settings_invalid_duplicate_port");
    assert_eq!(
        rig.manager.settings_error().as_deref(),
        Some("settings_invalid_duplicate_port")
    );
    // Nothing applied, nothing stopped: B keeps running; the instances are the same.
    assert_eq!(rig.manager.layout(), layout);
    assert!(is(&rig.manager, B, ServerState::Running));
    assert_eq!(rig.manager.start(A), Err(Refusal::SettingsUnusable));
    assert_eq!(rig.manager.restart(B), Err(Refusal::SettingsUnusable));
    assert!(rig.manager.start_all().is_empty());
    assert!(rig.manager.autostart().is_empty());
    assert!(rig.manager.stop(B).is_ok(), "stopping is always allowed");
    rig.until("B stopped", |m| is(m, B, ServerState::Stopped));
    // A valid file again: usable.
    rig.manager.apply(&two());
    assert_eq!(rig.manager.settings_error(), None);
    rig.manager.start(B).unwrap();
    rig.until("B running", |m| is(m, B, ServerState::Running));
}

#[test]
fn a_crash_while_the_file_is_unusable_is_not_restarted_on_old_values() {
    let mut rig = rig();
    rig.mode(A, Mode::Crash);
    rig.manager
        .apply(&settings(vec![instance(A, "Crashing", 9001)]));
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.load_failed("settings_invalid_json");
    rig.until("A refused to restart", |m| {
        is(
            m,
            A,
            ServerState::Error(ErrorKind::SettingsInvalid("settings_invalid_json".into())),
        )
    });
    assert_eq!(rig.launches_of(A).len(), 1);
}

#[test]
fn a_file_that_was_never_valid_starts_nothing() {
    let mut rig = rig();
    rig.manager.load_failed("settings_v1_needs_update");
    assert!(!rig.manager.has_loaded());
    assert!(rig.manager.statuses().is_empty());
    assert!(rig.manager.autostart().is_empty());
    rig.settle(50);
    assert!(rig.launches.lock().unwrap().is_empty());
}

#[test]
fn autostart_starts_only_the_instances_that_ask_for_it() {
    let mut rig = rig();
    let mut mixed = two();
    mixed.instances[1].server_autostart = false;
    rig.manager.apply(&mixed);
    assert_eq!(rig.manager.autostart(), [A.to_owned()]);
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.settle(100);
    assert!(is(&rig.manager, B, ServerState::Stopped));
    assert!(rig.launches_of(B).is_empty());
    // No instance: nothing at all.
    let mut empty = super::tests::rig();
    empty.manager.apply(&Settings::default());
    assert!(empty.manager.autostart().is_empty());
}

#[test]
fn no_supervisor_launches_anything_but_its_own_instance() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    for (owner, args) in rig.launches.lock().unwrap().iter() {
        let at = args.iter().position(|a| a == "--instance").unwrap();
        assert_eq!(&args[at + 1], owner);
        assert!(!args.iter().any(|a| a.to_lowercase().contains("token")));
    }
}

/// Terminating a child that ignores the stop ends that child only.
#[test]
fn a_terminated_child_is_only_ever_the_supervisors_own() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager.apply(&two());
    rig.manager.autostart();
    rig.until("both running", |m| {
        is(m, A, ServerState::Running) && is(m, B, ServerState::Running)
    });
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    assert_eq!(
        status_of(&rig.manager, A).snapshot.last_exit,
        Some(LastExit::Forced)
    );
    assert!(
        is(&rig.manager, B, ServerState::Running),
        "B's child was not touched"
    );
}

// ---- Review round 1: the board, the commit boundary, retirement (F-01 to F-03) ----

/// Records the board at the end of every critical section the manager writes in.
fn record_boards(rig: &mut Rig) -> Arc<Mutex<Vec<Board>>> {
    let boards: Arc<Mutex<Vec<Board>>> = Arc::default();
    let into = Arc::clone(&boards);
    rig.manager.hook = Some(Box::new(move |board: &Board| {
        into.lock().unwrap().push(board.clone())
    }));
    boards
}

fn supervisor_of<'a>(rig: &'a Rig, id: &str) -> &'a Supervisor {
    rig.manager
        .entries
        .iter()
        .find(|e| e.saved.id == id)
        .and_then(|e| e.supervisor.as_ref())
        .expect("a supervisor")
}

fn moved(mut settings: Settings, at: usize, target: &str) -> Settings {
    settings.instances[at].vault_path = target.into();
    settings
}

/// Slice 2C-4, review round 2 (R2-F1): A runs on target A; another program moves A's target to B
/// in the file; the dialog's save is then answered after its thread's end was seen (the UI took it
/// as not known and made the manager start nothing). Each late result is handed to the manager the
/// way `Ui::on_controller` hands it (`take_reading`): a save that took is a new reading (applied,
/// the moved target held); every other result keeps the restriction (A's old target is never
/// started, B's is never taken), however often it comes.
#[test]
fn a_late_save_result_never_lifts_the_restriction_except_as_a_new_valid_reading() {
    use crate::controller::SAVE_UNKNOWN;
    use crate::settings::{Conflict, Refusal as RuleRefusal, SettingsError};
    let refused = || {
        SaveOutcome::Refused(RuleRefusal {
            instance: Some(0),
            error: SettingsError::Invalid("name"),
        })
    };
    let lasting = [
        SaveOutcome::Failed,
        refused(),
        SaveOutcome::Conflict(Conflict::Changed),
        SaveOutcome::Conflict(Conflict::Removed),
        SaveOutcome::Conflict(Conflict::Created),
        SaveOutcome::Conflict(Conflict::Unreadable),
        SaveOutcome::Conflict(Conflict::Unusable("settings_invalid_json".into())),
        SaveOutcome::Unknown,
    ];
    for outcome in lasting {
        let mut rig = rig();
        rig.manager.apply(&two());
        rig.manager.start(A).unwrap();
        rig.until("A running", |m| is(m, A, ServerState::Running));
        let pid = status_of(&rig.manager, A).snapshot.pid;
        // The UI's own step when the thread's end comes first (path A).
        rig.manager.load_failed(SAVE_UNKNOWN);
        // The late result, twice (a repeated delivery); not a new reading of the file.
        for _ in 0..2 {
            let changes = rig.manager.take_reading(None, Some(&outcome));
            assert!(changes.is_empty(), "{outcome:?}");
            assert_eq!(
                rig.manager.settings_error().as_deref(),
                Some(SAVE_UNKNOWN),
                "{outcome:?}"
            );
            assert!(!late_result_lifts(&outcome), "{outcome:?}");
        }
        // Nothing starts on what the manager had: not B, not A again, not by Start All.
        assert_eq!(
            rig.manager.start(B),
            Err(Refusal::SettingsUnusable),
            "{outcome:?}"
        );
        assert_eq!(
            rig.manager.restart(A),
            Err(Refusal::SettingsUnusable),
            "{outcome:?}"
        );
        assert!(rig.manager.start_all().is_empty(), "{outcome:?}");
        // What runs keeps running on its old target; the other program's target B is not taken.
        let a = status_of(&rig.manager, A);
        assert_eq!(a.snapshot.pid, pid, "{outcome:?}");
        assert_eq!(a.saved.vault_path, two().instances[0].vault_path);
        assert_eq!(a.hold, None, "{outcome:?}");
        // Stopped (always allowed), A cannot be started again on the old settings. (A crash's
        // restart and a prepared start are refused the same way under `load_failed`:
        // `a_crash_while_the_file_is_unusable_is_not_restarted_on_old_values` and the epoch tests.)
        let _ = rig.manager.stop(A);
        rig.until("A stopped", |m| !is(m, A, ServerState::Running));
        assert_eq!(
            rig.manager.start(A),
            Err(Refusal::SettingsUnusable),
            "{outcome:?}"
        );
        // Recovered only by a valid reading (the tray's restart reads the file; here, a reload):
        // the moved target is then held, and nothing starts by itself.
        let theirs = moved(two(), 0, r"C:\Vaults\B-target.sqlite3");
        rig.manager.take_reading(Some((None, Some(&theirs))), None);
        assert_eq!(rig.manager.settings_error(), None);
        assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
        assert_eq!(
            rig.manager.start(A),
            Err(Refusal::Held(Hold::TargetChanged))
        );
        rig.settle(100);
        assert!(
            !is(&rig.manager, B, ServerState::Running),
            "nothing starts by itself"
        );
    }
    // A save that took (the dialog's own, target B): a new valid reading, applied as one.
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.load_failed(SAVE_UNKNOWN);
    let saved = moved(two(), 0, r"C:\Vaults\B-target.sqlite3");
    assert!(!late_result_lifts(&SaveOutcome::Saved));
    let changes = rig
        .manager
        .take_reading(Some((None, Some(&saved))), Some(&SaveOutcome::Saved));
    assert!(
        changes.contains(&Change::TargetHeld(A.into())),
        "{changes:?}"
    );
    assert_eq!(rig.manager.settings_error(), None);
    rig.until("A stopped and held", |m| !is(m, A, ServerState::Running));
    assert_eq!(
        rig.manager.start(A),
        Err(Refusal::Held(Hold::TargetChanged))
    );
    rig.settle(100);
    assert!(
        !is(&rig.manager, B, ServerState::Running),
        "nothing starts by itself"
    );
    // The same result again (not a new reading): nothing more changes.
    assert!(rig
        .manager
        .take_reading(None, Some(&SaveOutcome::Saved))
        .is_empty());
    // A new reading of a file whose save's result is not known (path B): restricted again.
    rig.manager.take_reading(
        Some((Some(SAVE_UNKNOWN), Some(&saved))),
        Some(&SaveOutcome::Unknown),
    );
    assert_eq!(rig.manager.settings_error().as_deref(), Some(SAVE_UNKNOWN));
    assert_eq!(rig.manager.start(B), Err(Refusal::SettingsUnusable));
}

fn never_on(rig: &Rig, id: &str, word: &str) -> bool {
    rig.launches_of(id)
        .iter()
        .flatten()
        .all(|arg| !arg.contains(word))
}

#[test]
fn no_board_state_ever_has_a_new_target_without_its_hold() {
    // F-01: every state a supervisor could see (the board after each write), through A -> B -> A
    // and another target, with A running.
    let mut rig = rig();
    let boards = record_boards(&mut rig);
    let baseline = two().instances[0].vault_path.clone();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.manager.apply(&two());
    rig.manager.apply(&moved(two(), 0, r"E:\Third\c.sqlite3"));
    rig.manager.load_failed("settings_invalid_json");
    rig.manager.apply(&moved(two(), 0, r"F:\Fourth\d.sqlite3"));
    let boards = boards.lock().unwrap();
    assert!(boards.len() >= 6, "{}", boards.len());
    for (n, board) in boards.iter().enumerate() {
        for slot in board.slots.values() {
            if slot.instance.id == A && !slot.retired && slot.hold.is_none() {
                assert!(
                    same_target(&slot.instance.vault_path, &baseline),
                    "board {n}: a new target with no hold: {slot:?}"
                );
            }
        }
    }
}

#[test]
fn a_start_prepared_before_a_target_change_is_never_let_run_after_it() {
    // F-01: the supervisor has its launch spec and its process (suspended); the target change is
    // accepted in that moment; the start must not go on.
    let mut rig = rig();
    rig.mode(A, Mode::Paused);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.release();
    rig.until("A not started", |m| {
        matches!(state_of(m, A), ServerState::Stopped | ServerState::Error(_))
    });
    rig.settle(200);
    assert_eq!(rig.resumed_of(A), 0, "the child never ran");
    assert_eq!(rig.launches_of(A).len(), 1);
    assert!(never_on(&rig, A, "Elsewhere"));
    assert_eq!(status_of(&rig.manager, A).hold, Some(Hold::TargetChanged));
    assert!(status_of(&rig.manager, A).snapshot.pid.is_none());
}

#[test]
fn a_start_prepared_before_a_change_and_its_undoing_is_still_not_let_run() {
    // A -> B -> A while a start is between its creation and its commit: the right to start was
    // withdrawn in between, so that start does not go on (a new one may).
    let mut rig = rig();
    rig.mode(A, Mode::Paused);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.manager.apply(&two());
    rig.release();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    rig.settle(150);
    assert_eq!(rig.resumed_of(A), 0);
    assert_eq!(status_of(&rig.manager, A).hold, None);
    rig.mode(A, Mode::Serve);
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    assert_eq!(rig.resumed_of(A), 1);
    assert!(never_on(&rig, A, "Elsewhere"));
}

#[test]
fn a_target_change_while_a_restart_stops_the_old_server_starts_nothing() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.restart(A).unwrap();
    rig.until("the restart's stop", |m| is(m, A, ServerState::Stopping));
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    rig.settle(300);
    assert_eq!(rig.launches_of(A).len(), 1, "the restart started nothing");
    assert!(never_on(&rig, A, "Elsewhere"));
}

#[test]
fn a_target_change_during_the_back_off_after_a_crash_starts_nothing() {
    let mut rig = rig();
    *rig.backoff.lock().unwrap() = Duration::from_millis(400);
    rig.mode(A, Mode::Crash);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A waits to be restarted", |m| {
        matches!(
            state_of(m, A),
            ServerState::Error(ErrorKind::Crashed {
                will_restart: true,
                ..
            })
        )
    });
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.settle(700);
    assert_eq!(rig.launches_of(A).len(), 1, "no restart after the change");
    assert!(never_on(&rig, A, "Elsewhere"));
}

#[test]
fn a_recovered_file_is_usable_only_together_with_every_change_it_brings() {
    // F-02: from an unusable file to a valid one that moves A's target and removes B. The first
    // board on which the file is usable again already has A held and B retired.
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.load_failed("settings_invalid_json");
    let boards = record_boards(&mut rig);
    let mut next = moved(two(), 0, r"D:\Elsewhere\b.sqlite3");
    next.instances.truncate(1);
    rig.manager.apply(&next);
    let boards = boards.lock().unwrap();
    let first_usable = boards
        .iter()
        .find(|b| b.unusable.is_none())
        .expect("usable again");
    let slot = |id: &str| {
        first_usable
            .slots
            .values()
            .find(|s| s.instance.id == id)
            .unwrap()
            .clone()
    };
    assert_eq!(slot(A).hold, Some(Hold::TargetChanged));
    assert!(slot(A).instance.vault_path.contains("Elsewhere"));
    assert!(slot(B).retired);
    // Every board written while it was not yet usable still refused every start.
    for board in boards.iter().take_while(|b| b.unusable.is_some()) {
        assert!(board.slots.keys().all(|i| board.verdict(*i).is_err()));
    }
}

#[test]
fn a_start_prepared_while_the_file_was_valid_is_not_let_run_after_it_became_unusable() {
    let mut rig = rig();
    rig.mode(A, Mode::Paused);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    rig.manager.load_failed("settings_invalid_json");
    // ...and recovered with a moved target, still before the commit.
    rig.manager
        .apply(&moved(two(), 0, r"D:\Elsewhere\b.sqlite3"));
    rig.release();
    rig.until("A not started", |m| {
        matches!(state_of(m, A), ServerState::Stopped | ServerState::Error(_))
    });
    rig.settle(150);
    assert_eq!(rig.resumed_of(A), 0);
}

#[test]
fn a_retired_supervisors_slot_is_never_shared_with_the_new_one() {
    // F-03: removed while it stops slowly, named again at once with the same target.
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let old = status_of(&rig.manager, A).incarnation;
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.manager.apply(&two());
    let new = status_of(&rig.manager, A).incarnation;
    assert_ne!(old, new);
    // The old supervisor's source refuses for good, whatever the new one's slot says.
    let mut old_source = BoardSource {
        board: Arc::clone(&rig.manager.board),
        incarnation: old,
        prepared: None,
    };
    assert!(matches!(
        old_source.prepare(),
        Err(Discard::Refused(ErrorKind::Held(code))) if code == "instance_removed"
    ));
    let board = lock(&rig.manager.board);
    assert!(board.slots[&old].retired);
    let fresh = &board.slots[&new];
    assert!(!fresh.retired);
    assert!(fresh.applied.is_none(), "nothing carried over");
    assert_eq!(fresh.predecessors.len(), 1);
}

#[test]
fn an_instance_named_again_starts_nothing_until_its_old_supervisor_has_ended() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang); // its stop takes the stop timeout and a termination
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    let mut again = two();
    again.instances[0].listen_port = 9100; // named again with another port
    rig.manager.apply(&again);
    rig.mode(A, Mode::Serve);
    assert_eq!(status_of(&rig.manager, A).previous, Previous::Stopping);
    assert_eq!(rig.manager.start(A), Err(Refusal::PreviousNotEnded));
    assert!(!rig.manager.start_all().contains(&A.to_owned()));
    // A Start that reaches the new supervisor anyway is refused by its source.
    supervisor_of(&rig, A).send(Command::Start);
    rig.until("refused", |m| {
        is(m, A, ServerState::Error(ErrorKind::PreviousNotEnded))
    });
    assert_eq!(rig.launches_of(A).len(), 1, "only the old one's");
    // Once the old one has ended with its child, the new one starts normally.
    rig.until("the old one ended", |m| {
        status_of(m, A).previous == Previous::Ended
    });
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    assert_eq!(status_of(&rig.manager, A).snapshot.port, Some(9100));
    assert_eq!(rig.resumed_of(A), 2);
}

#[test]
fn an_instance_named_again_during_its_restart_never_runs_twice() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.restart(A).unwrap();
    rig.until("the restart's stop", |m| is(m, A, ServerState::Stopping));
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.manager.apply(&two());
    rig.mode(A, Mode::Serve);
    rig.until("the old one ended", |m| {
        status_of(m, A).previous == Previous::Ended
    });
    rig.settle(100);
    assert_eq!(
        rig.launches_of(A).len(),
        1,
        "the old restart started nothing"
    );
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    assert_eq!(rig.resumed_of(A), 2);
}

#[test]
fn removing_and_naming_again_repeatedly_leaves_one_supervisor_that_may_start() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let only_b = settings(vec![instance(B, "Work", 8766)]);
    for _ in 0..3 {
        rig.manager.apply(&only_b);
        rig.manager.apply(&two());
    }
    rig.until("every old one ended", |m| {
        status_of(m, A).previous == Previous::Ended
    });
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.settle(100);
    assert_eq!(rig.resumed_of(A), 2, "the first and the last only");
    let supervisors = rig
        .trackers
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, ..)| id == A)
        .count();
    assert_eq!(supervisors, 4, "one per form of the instance");
}

#[test]
fn an_old_server_whose_end_is_not_confirmed_keeps_the_new_one_from_starting() {
    let mut rig = rig();
    rig.mode(A, Mode::Unkillable);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.manager.apply(&two());
    rig.until("the old one gave up", |m| {
        status_of(m, A).previous == Previous::Unconfirmed
    });
    assert_eq!(rig.manager.start(A), Err(Refusal::PreviousNotEnded));
    rig.settle(100);
    assert_eq!(rig.launches_of(A).len(), 1);
}

#[test]
fn the_quit_also_ends_the_supervisors_of_removed_instances() {
    let mut rig = rig();
    rig.mode(A, Mode::Hang);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    let old = rig
        .trackers
        .lock()
        .unwrap()
        .iter()
        .find(|(id, ..)| id == A)
        .map(|(.., tracker)| Arc::clone(tracker))
        .unwrap();
    assert!(!old.settled(), "still stopping");
    let supervisors = rig.manager.begin_quit();
    assert_eq!(supervisors.len(), 2, "B's and the retiring one of A");
    assert!(finish_all(
        supervisors,
        Instant::now() + Duration::from_secs(5)
    ));
    assert!(old.settled());
}

// ---- F-06, F-09: hosts, restarts, stops, reports ----

#[test]
fn changed_host_names_are_told_apart_and_only_while_the_old_ones_are_in_effect() {
    let mut rig = rig();
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    // A name only: a restart is needed, but no Host warning.
    let mut renamed = two();
    renamed.instances[0].name = "Personal 2".into();
    rig.manager.apply(&renamed);
    let a = status_of(&rig.manager, A);
    assert!(a.restart_needed && !a.hosts_changed);
    // Another Host name: the warning.
    let mut hosts = two();
    hosts.instances[0].allow_hosts = vec!["a.example:443".into()];
    rig.manager.apply(&hosts);
    let a = status_of(&rig.manager, A);
    assert!(a.restart_needed && a.hosts_changed);
    // A restart that fails is not taken as applied: refused by the server, nothing runs and
    // nothing claims the old permissions are in effect.
    rig.mode(A, Mode::Refuse);
    rig.manager.restart(A).unwrap();
    rig.until("A refused", |m| {
        matches!(
            state_of(m, A),
            ServerState::Error(ErrorKind::VaultRefused(_))
        )
    });
    let a = status_of(&rig.manager, A);
    assert!(!a.hosts_changed && !a.restart_needed, "not running: {a:?}");
    // A restart that succeeds applies them: no warning.
    rig.mode(A, Mode::Serve);
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    assert!(!status_of(&rig.manager, A).hosts_changed);
    // Stopped: nothing is in effect, no warning.
    rig.manager.apply(&two());
    assert!(status_of(&rig.manager, A).hosts_changed);
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    assert!(!status_of(&rig.manager, A).hosts_changed);
}

#[test]
fn a_restart_of_an_instance_that_does_not_run_is_refused_when_it_arrives() {
    let mut rig = rig();
    rig.manager.apply(&two());
    assert_eq!(rig.manager.restart(A), Err(Refusal::NotRunning));
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.stop(A).unwrap();
    rig.until("A stopped", |m| is(m, A, ServerState::Stopped));
    assert_eq!(rig.manager.restart(A), Err(Refusal::NotRunning));
    rig.settle(100);
    assert_eq!(rig.launches_of(A).len(), 1);
}

#[test]
fn stop_cancels_a_pending_restart_and_stop_all_keeps_errors_shown() {
    let mut rig = rig();
    *rig.backoff.lock().unwrap() = Duration::from_millis(400);
    rig.mode(A, Mode::Crash);
    rig.mode(C, Mode::Refuse);
    let mut three = two();
    three.instances.push(instance(C, "Third", 8767));
    rig.manager.apply(&three);
    rig.manager.start(A).unwrap();
    rig.manager.start(C).unwrap();
    rig.until("A pending, C refused", |m| {
        matches!(
            state_of(m, A),
            ServerState::Error(ErrorKind::Crashed {
                will_restart: true,
                ..
            })
        ) && matches!(
            state_of(m, C),
            ServerState::Error(ErrorKind::VaultRefused(_))
        )
    });
    assert!(rig.manager.can_stop_all());
    rig.manager.stop_all();
    rig.until("A no longer pending", |m| {
        state_of(m, A)
            == ServerState::Error(ErrorKind::Crashed {
                exit: Some(101),
                will_restart: false,
            })
    });
    rig.settle(600);
    assert_eq!(rig.launches_of(A).len(), 1, "the restart was cancelled");
    assert!(
        matches!(
            state_of(&rig.manager, C),
            ServerState::Error(ErrorKind::VaultRefused(_))
        ),
        "Stop All did not wipe the refusal"
    );
    // The instance's own Stop acknowledges.
    rig.manager.stop(C).unwrap();
    rig.until("C acknowledged", |m| is(m, C, ServerState::Stopped));
}

#[test]
fn a_repeated_report_is_taken_once() {
    let mut rig = rig();
    rig.manager.apply(&two());
    let incarnation = status_of(&rig.manager, A).incarnation;
    let mut report = Snapshot::initial();
    report.seq = 5;
    report.state = ServerState::Starting;
    assert!(rig.manager.on_snapshot(A, incarnation, report.clone()));
    assert!(!rig.manager.on_snapshot(A, incarnation, report.clone()));
    report.seq = 4;
    assert!(!rig.manager.on_snapshot(A, incarnation, report));
}

#[test]
fn host_names_are_compared_as_a_set_without_regard_to_case_or_order() {
    let mut a = instance(A, "Personal", 8765);
    let mut b = a.clone();
    a.allow_hosts = vec!["A.example:443".into(), "b.example:443".into()];
    b.allow_hosts = vec!["b.example:443".into(), "a.EXAMPLE:443".into()];
    assert!(!hosts_differ(&a, &b));
    assert!(!server_fields_differ(&a, &b));
    b.allow_hosts.pop();
    assert!(hosts_differ(&a, &b));
}

// ---- Review round 2 ----

#[test]
fn a_restart_is_offered_for_a_running_server_only_not_one_still_starting() {
    let mut rig = rig();
    rig.mode(A, Mode::Paused);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.wait_entered(A);
    rig.until("A starting", |m| is(m, A, ServerState::Starting));
    assert_eq!(rig.manager.restart(A), Err(Refusal::NotRunning));
    rig.release();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    rig.manager.restart(A).unwrap();
}

#[test]
fn a_supervisor_that_panicked_owning_its_server_is_shown_unconfirmed_and_blocks_its_successor() {
    // NEW-3: its thread dies while its child runs: the child's end is not confirmed, for good.
    let mut rig = rig();
    rig.mode(A, Mode::Panic);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    let tracker = rig
        .trackers
        .lock()
        .unwrap()
        .iter()
        .find(|(id, ..)| id == A)
        .map(|(.., tracker)| Arc::clone(tracker))
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !tracker.lost_a_child() {
        assert!(Instant::now() < until, "the panic was recorded");
        thread::sleep(Duration::from_millis(5));
    }
    rig.manager
        .apply(&settings(vec![instance(B, "Work", 8766)]));
    rig.manager.apply(&two());
    rig.mode(A, Mode::Serve);
    assert_eq!(status_of(&rig.manager, A).previous, Previous::Unconfirmed);
    assert_eq!(rig.manager.start(A), Err(Refusal::PreviousNotEnded));
    // And the quit is not clean.
    let supervisors = rig.manager.begin_quit();
    assert!(!finish_all(
        supervisors,
        Instant::now() + Duration::from_secs(5)
    ));
}

#[test]
fn a_quit_whose_server_end_is_not_confirmed_is_not_clean() {
    // NEW-2: the thread ends, the child's exit is never seen.
    let mut rig = rig();
    rig.mode(A, Mode::Unkillable);
    rig.manager.apply(&two());
    rig.manager.start(A).unwrap();
    rig.until("A running", |m| is(m, A, ServerState::Running));
    let supervisors = rig.manager.begin_quit();
    let ends = finish_each(supervisors, Instant::now() + Duration::from_secs(5));
    assert!(ends.contains(&Finish::ChildUnconfirmed), "{ends:?}");
    assert!(ends.contains(&Finish::Clean), "B's: {ends:?}");
}
