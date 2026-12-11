//! The process supervisor: owns the `memocampus-mcp` child and its state, on a thread of its own so
//! that a UI (Slice 2) never waits for a process. The UI sends `Command`s and reads `Snapshot`s.
//!
//! The Windows specifics (creating the process, the job object, the management pipe) are behind
//! `Launcher` and `ManagedChild`, so the state machine is tested here with scripted children and
//! against a real process in `tests/`.
//!
//! Rules this file enforces:
//! - `Running` only after the server said it is listening. Never before, never on a guess.
//! - A refusal to start (vault not published, port taken, bad arguments) is not retried and never
//!   falls back to another port or another vault.
//! - Only a crash is retried, within `RestartPolicy`'s bound; then `Error(CrashLoop)`.
//! - A stop asks over the management channel first, and only the child this supervisor started is
//!   ever terminated, through the handle it holds. Nothing here looks a process up by name or id.
//! - A start has a commit boundary (Issue #105, Slice 2B, review round 1): the process is created
//!   suspended, the source is asked once more, and only then does the child run (`Core::start`).
//! - The newest intent wins: a stop (Stop, Halt, Quit) outdates every start asked before it, queued
//!   or in flight; the quit is irreversible (`Intent`). Commands are otherwise taken in order.
//! - The generation a child says it pinned (Issue #105, Slice 2C-6B, `notice`) is read from that
//!   child's own channel without waiting, within the start's budget (`start_timeout` from its
//!   resume), and is recorded for that child's start only (`RunningGeneration`): a new start, an
//!   exit or a stop clears it, and a confirmed one is never replaced. It is never what makes a
//!   server `Running`.

use crate::classify::{classify_line, Diag, EXIT_REFUSED};
use crate::notice::NoticePoll;
use crate::state::{
    error_for_refusal, ErrorKind, LastExit, LaunchId, RestartPolicy, RunningGeneration,
    ServerState, Snapshot, VaultStatus,
};
use std::ffi::OsString;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What to start: the arguments of one instance (`settings::Instance::server_args`). The
/// executable, its environment and the management channel belong to the launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchError {
    ExeMissing,
    Failed,
}

/// A started server process, as the supervisor sees it.
pub trait ManagedChild: Send {
    fn pid(&self) -> u32;
    /// Lets a child that was created suspended run (see `Launcher::launch`). Called once, after
    /// the start was committed; a child that is never resumed never runs a single instruction.
    fn resume(&mut self) -> io::Result<()>;
    /// The exit code once it has ended, `None` while it runs.
    fn try_exit(&mut self) -> io::Result<Option<i32>>;
    /// Asks it to stop over the management channel. Errors when the channel is gone.
    fn request_stop(&mut self) -> io::Result<()>;
    /// Ends this child now. Only ever this child: it is the handle the supervisor created.
    fn terminate(&mut self) -> io::Result<()>;
    /// What its generation notice channel holds now (Slice 2C-6B), without waiting for anything.
    /// A child with no such channel has nothing to say.
    fn poll_notice(&mut self) -> NoticePoll {
        NoticePoll::Absent
    }
    /// Gives its notice channel up: nothing more is read from it (its end is closed).
    fn end_notice(&mut self) {}
}

pub struct Launched {
    pub child: Box<dyn ManagedChild>,
    /// The child's stderr, line by line, until it ends.
    pub lines: Receiver<String>,
}

pub trait Launcher: Send {
    /// Creates the process **suspended**: it exists (in its job, with its handles) but runs nothing
    /// until `ManagedChild::resume`. The supervisor resumes it only once the start is committed.
    fn launch(&mut self, spec: &LaunchSpec) -> Result<Launched, LaunchError>;
}

/// Why a start was not carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discard {
    /// It may not start: reported as the supervisor's error.
    Refused(ErrorKind),
    /// A newer decision took its place (the settings it was prepared from changed, the tray is
    /// quitting): nothing is reported as an error, the supervisor is simply stopped.
    Superseded,
}

pub struct Prepared {
    pub spec: LaunchSpec,
    /// Handed back to `commit`: which state of the source the spec was prepared from.
    pub ticket: u64,
}

/// Asked at every start (the user's, a restart's, and a restart after a crash), in two steps around
/// the creation of the process:
///
/// 1. `prepare`: what to start now, or why nothing may be started (the settings are not usable,
///    the instance is held). Nothing is created when it refuses.
/// 2. `commit`, after the process was created suspended and before it runs: whether that start
///    still stands. This is the **commit boundary**: a change the source accepted before `commit`
///    makes it refuse, and the child is ended without ever having run. A change accepted after
///    commit finds a resumed child and can issue a stop if the operation calls for one.
///
/// A source must decide each step in one critical section of its own state, so that no change is
/// seen half made.
///
/// `commit` names the start it lets through (`LaunchId`, Slice 2C-3 review round 1): the source
/// records with that id what the start was given. The supervisor puts the id on its snapshots only
/// once the child was resumed, so a state it reports and a record of the source are of the same
/// start exactly when their ids are equal. (A commit whose child then fails to resume leaves a
/// record no snapshot ever carries.)
pub trait LaunchSource: Send {
    fn prepare(&mut self) -> Result<Prepared, Discard>;
    /// On approval, call `resume` once inside the source's commit critical section.
    fn commit(
        &mut self,
        ticket: u64,
        resume: &mut dyn FnMut() -> Result<(), Discard>,
    ) -> Result<LaunchId, Discard>;
}

/// A plain function is a source whose answer never goes stale: it refuses in `prepare` or never.
impl<F> LaunchSource for F
where
    F: FnMut() -> Result<LaunchSpec, ErrorKind> + Send,
{
    fn prepare(&mut self) -> Result<Prepared, Discard> {
        self()
            .map(|spec| Prepared { spec, ticket: 0 })
            .map_err(Discard::Refused)
    }
    fn commit(
        &mut self,
        _ticket: u64,
        resume: &mut dyn FnMut() -> Result<(), Discard>,
    ) -> Result<LaunchId, Discard> {
        resume()?;
        Ok(LaunchId::UNRECORDED)
    }
}

pub type SpecSource = Box<dyn LaunchSource>;
pub type Observer = Box<dyn FnMut(&Snapshot) + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Start, if nothing runs.
    Start,
    /// Stop the server (if any), cancel a pending restart after a crash, and acknowledge an error
    /// (the state becomes `Stopped`): the user's own Stop.
    Stop,
    /// Stop the server (if any) and cancel a pending restart, but keep an error that is shown: Stop
    /// All, and the tray's own stop of a held instance.
    Halt,
    /// Stop the running server and start again with the source's current answer. Only for a server
    /// that runs (or waits to be restarted after a crash): never a start in disguise.
    Restart,
    /// Stop the server (if any) and end the supervisor. Irreversible.
    Quit,
}

/// What the handle and the supervisor's thread share about the user's intent, apart from the
/// command queue: the queue is read in order, this is seen at once. Behind one lock (review round
/// 2, 11.1 and 11.2), which is the linearization point of a stop against a start:
/// - every `send` takes it, so its stamp and its place in the queue are decided together, whatever
///   thread sends (the product sends from one thread; the lock makes that no precondition);
/// - the supervisor takes it around the commit and the resume of a new child: a stop sent before
///   that moment means the child never runs; a stop sent after it is queued behind a child that
///   runs, and ends it.
///
/// Lock order: this lock, then the source's (the board's, in the manager). Nobody takes them the
/// other way round, and nothing is waited for under either.
#[derive(Default)]
struct IntentState {
    /// Set by `request_quit` (and by `Quit`): no start of any kind begins or is committed after it.
    quit: bool,
    /// Bumped by every Stop, Halt and Quit when it is sent. A start carries the value it was asked
    /// under; if a stop was sent since, that start is older than the stop and is not carried out.
    stops: u64,
}

impl IntentState {
    fn outdated(&self, stamp: u64) -> bool {
        self.quit || self.stops != stamp
    }
}

type Intent = Mutex<IntentState>;

fn lock_intent(intent: &Intent) -> std::sync::MutexGuard<'_, IntentState> {
    intent.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a supervisor ended when it was waited for (`Supervisor::finish_by`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Its thread ended and every child it created was seen to exit.
    Clean,
    /// Its thread ended, but a child's exit could not be confirmed (its job object ends it when the
    /// tray exits).
    ChildUnconfirmed,
    /// Its thread panicked (and the end of its child is not confirmed either).
    Panicked,
    /// It had not ended by the deadline.
    TimedOut,
}

/// Whether the supervisor's thread has ended and whether a child of it may still exist: what decides
/// that a supervisor which replaces it (the same instance named again) may start a child of its own.
#[derive(Debug, Default)]
pub struct Tracker {
    /// The thread has ended (it can start nothing any more).
    ended: AtomicBool,
    /// A child of it exists, created and not yet seen to have exited.
    owns: AtomicBool,
    /// A child of it was ended and its exit could not be confirmed. Never cleared: what that child
    /// does is not known (its job object ends it when the tray exits).
    lost: AtomicBool,
}

impl Tracker {
    /// The thread ended and every child it created was seen to exit. Once false after the thread
    /// ended, false for good.
    pub fn settled(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
            && !self.owns.load(Ordering::SeqCst)
            && !self.lost.load(Ordering::SeqCst)
    }

    /// A child's exit could not be confirmed.
    pub fn lost_a_child(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub(crate) fn child_exit_confirmed(&self) -> bool {
        !self.owns.load(Ordering::SeqCst) && !self.lost_a_child()
    }
}

/// A command with the stop count it was sent under.
struct Message {
    command: Command,
    stamp: u64,
    stopped: Option<Sender<StopConfirmation>>,
}

fn send_command(
    commands: &Sender<Message>,
    intent: &Intent,
    command: Command,
    stopped: Option<Sender<StopConfirmation>>,
) {
    let mut intent = lock_intent(intent);
    let stamp = match command {
        Command::Start | Command::Restart => intent.stops,
        Command::Stop | Command::Halt => {
            intent.stops += 1;
            intent.stops
        }
        Command::Quit => {
            intent.quit = true;
            intent.stops += 1;
            intent.stops
        }
    };
    let _ = commands.send(Message {
        command,
        stamp,
        stopped,
    });
}

/// A stop addressed to one supervisor incarnation. Its reply follows that supervisor's stop
/// and any in-flight launch, and reflects process-handle ownership rather than the snapshot.
pub(crate) struct StopReceipt {
    commands: Sender<Message>,
    intent: Arc<Intent>,
}

pub(crate) struct StopConfirmation {
    pub confirmed: bool,
    pub was_running: bool,
}

impl StopReceipt {
    pub(crate) fn request(self) -> Receiver<StopConfirmation> {
        let (stopped, done) = mpsc::channel();
        send_command(&self.commands, &self.intent, Command::Stop, Some(stopped));
        done
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timings {
    /// From the launch to the "listening" line.
    pub start_timeout: Duration,
    /// From the stop request to the exit, before the child is terminated.
    pub stop_timeout: Duration,
    /// How long a terminated child is waited for.
    pub kill_wait: Duration,
    pub poll: Duration,
}

impl Timings {
    pub fn standard() -> Self {
        Self {
            start_timeout: Duration::from_secs(10),
            // The server gives open connections 5 s at shutdown; this leaves it a margin.
            stop_timeout: Duration::from_secs(8),
            kill_wait: Duration::from_secs(3),
            poll: Duration::from_millis(100),
        }
    }
}

/// What the server says when it refuses to start: kept, so the exit can be explained.
fn is_refusal(diag: &Diag) -> bool {
    matches!(
        diag,
        Diag::PortInUse | Diag::ListenFailed(_) | Diag::VaultRefused(_) | Diag::CannotStart(_)
    )
}

struct Live {
    child: Box<dyn ManagedChild>,
    lines: Receiver<String>,
    started: Instant,
    /// The last refusal-type thing the server said.
    said: Option<Diag>,
    /// Its generation notice is still looked for (Slice 2C-6B).
    notice: bool,
}

struct Core {
    launcher: Box<dyn Launcher>,
    source: SpecSource,
    timings: Timings,
    policy: RestartPolicy,
    observer: Observer,
    shared: Arc<Mutex<Snapshot>>,
    snap: Snapshot,
    live: Option<Live>,
    /// A restart after a crash: when, and the stop count it was decided under.
    restart_at: Option<(Instant, u64)>,
    commands: Receiver<Message>,
    intent: Arc<Intent>,
    tracker: Arc<Tracker>,
}

/// The handle a UI holds. Dropping it stops the server and the thread.
pub struct Supervisor {
    commands: Sender<Message>,
    shared: Arc<Mutex<Snapshot>>,
    intent: Arc<Intent>,
    tracker: Arc<Tracker>,
    thread: Option<JoinHandle<()>>,
}

impl Supervisor {
    pub fn spawn(
        launcher: Box<dyn Launcher>,
        source: SpecSource,
        timings: Timings,
        policy: RestartPolicy,
        observer: Observer,
    ) -> Self {
        let (commands, receive) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Snapshot::initial()));
        let intent = Arc::new(Intent::default());
        let tracker = Arc::new(Tracker::default());
        let core = Core {
            launcher,
            source,
            timings,
            policy,
            observer,
            shared: Arc::clone(&shared),
            snap: Snapshot::initial(),
            live: None,
            restart_at: None,
            commands: receive,
            intent: Arc::clone(&intent),
            tracker: Arc::clone(&tracker),
        };
        let thread = thread::Builder::new()
            .name("supervisor".into())
            .spawn(move || core.run())
            .expect("the supervisor thread starts");
        Self {
            commands,
            shared,
            intent,
            tracker,
            thread: Some(thread),
        }
    }

    /// Queues a command. A stop (Stop, Halt, Quit) takes effect on every start asked before it at
    /// once, even while those are still queued or already being carried out (see `Intent`).
    pub fn send(&self, command: Command) {
        send_command(&self.commands, &self.intent, command, None);
    }

    pub(crate) fn stop_receipt(&self) -> StopReceipt {
        StopReceipt {
            commands: self.commands.clone(),
            intent: Arc::clone(&self.intent),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().expect("snapshot lock").clone()
    }

    /// Whether its thread has ended and whether a child of it may still exist.
    pub fn tracker(&self) -> Arc<Tracker> {
        Arc::clone(&self.tracker)
    }

    /// Stops the server and waits for the supervisor thread to end.
    pub fn shutdown(mut self) {
        self.finish();
    }

    /// Whether its thread has ended (after `request_quit`, once its server is stopped).
    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(|thread| thread.is_finished())
    }

    /// The irreversible end: from this call on, no start of any kind begins or is committed (the
    /// queued ones included), and the supervisor stops its server and ends. It does not wait: many
    /// supervisors are asked first and then waited for together (`finish_by`), so their stops run
    /// side by side.
    pub fn request_quit(&self) {
        self.send(Command::Quit);
    }

    /// Asks it to quit and waits for its thread until `deadline`. Only `Finish::Clean` is a clean
    /// end: the thread ended and its children were seen to exit. A supervisor still busy at the
    /// deadline is let go: its thread finishes its bounded stop on its own (it can start nothing any
    /// more), and whatever outlives the tray is ended by the child's job object when the tray exits.
    pub fn finish_by(mut self, deadline: Instant) -> Finish {
        self.request_quit();
        let tracker = Arc::clone(&self.tracker);
        let Some(thread) = self.thread.take() else {
            return if tracker.settled() {
                Finish::Clean
            } else {
                Finish::ChildUnconfirmed
            };
        };
        while !thread.is_finished() {
            if Instant::now() >= deadline {
                return Finish::TimedOut; // the handle is dropped: detached, never joined here
            }
            thread::sleep(Duration::from_millis(10));
        }
        match thread.join() {
            Err(_) => Finish::Panicked,
            Ok(()) if tracker.settled() => Finish::Clean,
            Ok(()) => Finish::ChildUnconfirmed,
        }
    }

    fn finish(&mut self) {
        self.request_quit();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Marks the thread ended however it ends. On a panic it is dropped while the `Core` (and so a
/// live child, its process handle and its job) still exists: the locals of `run` go before its
/// `self`. A child still owned then was not seen to exit, so it is recorded as lost, for good; the
/// job handle that the unwinding drops right after ends that child when no other handle to the job
/// remains.
struct Ended(Arc<Tracker>);

impl Drop for Ended {
    fn drop(&mut self) {
        if self.0.owns.load(Ordering::SeqCst) {
            self.0.lost.store(true, Ordering::SeqCst);
        }
        self.0.ended.store(true, Ordering::SeqCst);
    }
}

impl Core {
    fn run(mut self) {
        let ended = Ended(Arc::clone(&self.tracker));
        loop {
            match self.commands.recv_timeout(self.timings.poll) {
                Ok(Message {
                    command: Command::Quit,
                    ..
                })
                | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
        lock_intent(&self.intent).quit = true;
        self.restart_at = None;
        self.stop_live();
        // Ended: one last report, so whoever waits for this supervisor to be gone (a supervisor
        // that replaces it) looks again.
        drop(ended);
        self.publish();
    }

    /// A start asked under `stamp` no longer stands: the supervisor is quitting, or a stop was
    /// sent after it.
    fn outdated(&self, stamp: u64) -> bool {
        lock_intent(&self.intent).outdated(stamp)
    }

    fn publish(&mut self) {
        self.snap.seq += 1;
        *self.shared.lock().expect("snapshot lock") = self.snap.clone();
        (self.observer)(&self.snap);
    }

    fn set_state(&mut self, state: ServerState) {
        self.snap.state = state;
        self.publish();
    }

    /// The command contract: commands are taken one at a time, in the order sent, and none is
    /// dropped or reordered. A start (Start, Restart) that is older than a stop sent after it, or
    /// that comes after the quit, is not carried out: the stop or the quit is the newer intent.
    fn handle(&mut self, message: Message) {
        let Message {
            command,
            stamp,
            stopped,
        } = message;
        match command {
            Command::Start => {
                if self.outdated(stamp) || self.live.is_some() {
                    return;
                }
                self.policy.reset();
                self.restart_at = None;
                self.snap.restarts = 0;
                self.start(stamp);
            }
            Command::Stop => {
                let was_running = self.live.is_some() && self.snap.state == ServerState::Running;
                self.restart_at = None;
                if self.live.is_some() {
                    self.stop_live();
                } else if matches!(self.snap.state, ServerState::Error(_)) {
                    // The user acknowledged the error (a pending restart is cancelled with it).
                    self.set_state(ServerState::Stopped);
                }
                if let Some(reply) = stopped {
                    let _ = reply.send(StopConfirmation {
                        confirmed: self.tracker.child_exit_confirmed(),
                        was_running,
                    });
                }
            }
            Command::Halt => {
                let pending = self.restart_at.take().is_some();
                if self.live.is_some() {
                    self.stop_live();
                } else if let ServerState::Error(ErrorKind::Crashed { exit, .. }) = self.snap.state
                {
                    if pending {
                        // The crash stays shown; it is just not retried any more.
                        self.set_state(ServerState::Error(ErrorKind::Crashed {
                            exit,
                            will_restart: false,
                        }));
                    }
                }
            }
            Command::Restart => {
                if self.outdated(stamp) || (self.live.is_none() && self.restart_at.is_none()) {
                    return;
                }
                self.restart_at = None;
                self.stop_live();
                self.policy.reset();
                self.snap.restarts = 0;
                self.start(stamp);
            }
            Command::Quit => {}
        }
    }

    fn fail(&mut self, kind: ErrorKind) {
        self.snap.port = None;
        self.snap.pid = None;
        self.snap.launch = None;
        self.snap.generation = RunningGeneration::None;
        self.set_state(ServerState::Error(kind));
    }

    /// Ends a child that will not be resumed, or whose state is unknown, and waits a bounded time
    /// for its exit. Records whether the exit was seen.
    fn end_child(&mut self, child: &mut dyn ManagedChild) -> Option<i32> {
        let _ = child.terminate();
        let until = Instant::now() + self.timings.kill_wait;
        let code = loop {
            match child.try_exit() {
                Ok(Some(code)) => break Some(code),
                _ if Instant::now() >= until => break None,
                _ => thread::sleep(Duration::from_millis(5)),
            }
        };
        self.child_gone(code.is_some());
        code
    }

    /// The child is gone: seen to exit (`confirmed`), or ended without its exit being seen.
    fn child_gone(&mut self, confirmed: bool) {
        if !confirmed {
            self.tracker.lost.store(true, Ordering::SeqCst);
        }
        self.tracker.owns.store(false, Ordering::SeqCst);
    }

    /// One start, asked under `stamp`. The order of the steps is the contract:
    /// 1. it is not carried out if it is outdated (quit, or a stop sent since);
    /// 2. the source prepares it (or refuses: nothing is created);
    /// 3. the process is created suspended;
    /// 4. the commit boundary, under the intent lock (and, inside it, the source's): outdated now,
    ///    or refused by the source's commit → the child is ended without having run; otherwise it
    ///    is resumed before the lock is let go and is this supervisor's live child. A stop sent
    ///    after this point is queued behind a running child and ends it.
    fn start(&mut self, stamp: u64) {
        if self.outdated(stamp) {
            return;
        }
        self.snap.vault = VaultStatus::Unknown;
        self.snap.port = None;
        self.snap.pid = None;
        self.snap.launch = None;
        self.snap.generation = RunningGeneration::None;
        self.set_state(ServerState::Starting);
        let prepared = match self.source.prepare() {
            Ok(prepared) => prepared,
            Err(discard) => return self.not_started(discard),
        };
        let Launched { mut child, lines } = match self.launcher.launch(&prepared.spec) {
            Ok(launched) => launched,
            Err(LaunchError::ExeMissing) => return self.fail(ErrorKind::McpMissing),
            Err(LaunchError::Failed) => return self.fail(ErrorKind::LaunchFailed),
        };
        self.tracker.owns.store(true, Ordering::SeqCst);
        let intent = Arc::clone(&self.intent);
        let guard = lock_intent(&intent);
        let verdict = if guard.outdated(stamp) {
            Err(Discard::Superseded)
        } else {
            self.source.commit(prepared.ticket, &mut || {
                child
                    .resume()
                    .map_err(|_| Discard::Refused(ErrorKind::LaunchFailed))
            })
        };
        drop(guard);
        let launch = match verdict {
            Ok(launch) => launch,
            Err(discard) => {
                self.end_child(child.as_mut());
                return self.not_started(discard);
            }
        };
        self.snap.pid = Some(child.pid());
        // From here on every report is about this start (until its child is gone), its generation
        // included: unverified until its own child says it (never another start's).
        self.snap.launch = Some(launch);
        self.snap.generation = RunningGeneration::Unverified(launch);
        self.live = Some(Live {
            child,
            lines,
            started: Instant::now(),
            said: None,
            notice: true,
        });
        self.publish();
    }

    fn not_started(&mut self, discard: Discard) {
        match discard {
            Discard::Refused(kind) => self.fail(kind),
            Discard::Superseded => {
                self.snap.port = None;
                self.snap.pid = None;
                self.snap.launch = None;
                self.snap.generation = RunningGeneration::None;
                self.set_state(ServerState::Stopped);
            }
        }
    }

    fn tick(&mut self) {
        let Some(live) = self.live.as_mut() else {
            if let Some((at, stamp)) = self.restart_at {
                if Instant::now() >= at {
                    self.restart_at = None;
                    self.start(stamp);
                }
            }
            return;
        };
        let exit = live.child.try_exit();
        let started = live.started;
        self.drain_lines();
        match exit {
            Ok(Some(code)) => self.on_exit(Some(code)),
            // Not knowing whether it runs is not "running": treat it as ended.
            Err(_) => {
                if let Some(mut live) = self.live.take() {
                    let code = self.end_child(live.child.as_mut());
                    self.live = Some(live);
                    self.on_exit(code);
                }
            }
            Ok(None) => {
                self.watch_notice();
                if self.snap.state == ServerState::Starting
                    && started.elapsed() >= self.timings.start_timeout
                {
                    self.stop_live();
                    self.fail(ErrorKind::StartTimeout);
                }
            }
        }
    }

    /// The live child's generation notice, looked at without waiting (Slice 2C-6B). Taken only as
    /// that child's start's (`snap.launch`), and only while that start's generation is unverified;
    /// given up when it is invalid, when the channel is absent, or once `start_timeout` has passed
    /// since the resume (the server says it before it listens, inside the same budget).
    fn watch_notice(&mut self) {
        let Some(live) = self.live.as_mut().filter(|live| live.notice) else {
            return;
        };
        let poll = live.child.poll_notice();
        let expired = live.started.elapsed() >= self.timings.start_timeout;
        if poll == NoticePoll::Waiting && !expired {
            return;
        }
        live.notice = false;
        live.child.end_notice();
        let NoticePoll::Generation(generation) = poll else {
            return;
        };
        let Some(launch) = self.snap.launch else {
            return;
        };
        if self.snap.generation == RunningGeneration::Unverified(launch) {
            self.snap.generation = RunningGeneration::Confirmed { launch, generation };
            self.publish();
        }
    }

    fn drain_lines(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let mut reached_listening = None;
        while let Ok(line) = live.lines.try_recv() {
            match classify_line(&line) {
                Diag::Listening { port } if self.snap.state == ServerState::Starting => {
                    reached_listening = Some(port);
                }
                diag if is_refusal(&diag) => live.said = Some(diag),
                _ => {}
            }
        }
        if let Some(port) = reached_listening {
            self.snap.port = Some(port);
            // Up. What the vault allows is not known from this, and is not claimed.
            self.set_state(ServerState::Running);
        }
    }

    /// The child ended without being asked (a stop goes through `stop_live`).
    fn on_exit(&mut self, code: Option<i32>) {
        // What it printed last is still in the pipe: read it before deciding why it ended.
        if let Some(live) = self.live.as_mut() {
            let deadline = Instant::now() + Duration::from_millis(300);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match live.lines.recv_timeout(left) {
                    Ok(line) => {
                        let diag = classify_line(&line);
                        if is_refusal(&diag) {
                            live.said = Some(diag);
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if code.is_some() {
            self.child_gone(true);
        }
        let said = self.live.take().and_then(|live| live.said);
        self.snap.pid = None;
        self.snap.launch = None;
        self.snap.generation = RunningGeneration::None;
        self.snap.port = None;
        self.snap.last_exit = code.map(LastExit::Code);
        let was_starting = self.snap.state == ServerState::Starting;
        if was_starting && code == Some(EXIT_REFUSED) {
            let error = error_for_refusal(said.as_ref());
            if let ErrorKind::VaultRefused(why) = &error {
                self.snap.vault = VaultStatus::Refused(why.clone());
            }
            return self.fail(error);
        }
        // It ended by itself after it said it was up, or without a recognised refusal: a crash.
        // The restart it may get is decided under the stops sent so far: a stop sent from now on
        // cancels it.
        match self.policy.on_crash(Instant::now()) {
            Some(wait) => {
                let stamp = lock_intent(&self.intent).stops;
                self.restart_at = Some((Instant::now() + wait, stamp));
                self.snap.restarts += 1;
                self.fail(ErrorKind::Crashed {
                    exit: code,
                    will_restart: true,
                });
            }
            None => self.fail(ErrorKind::CrashLoop),
        }
    }

    /// Stops the child: over the management channel first, and only if it has not ended within
    /// `stop_timeout` by terminating this one process. Ends in `Stopped`.
    fn stop_live(&mut self) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        self.set_state(ServerState::Stopping);
        // The channel may already be gone (the child ended): then the exit shows below.
        let _ = live.child.request_stop();
        let deadline = Instant::now() + self.timings.stop_timeout;
        let mut forced = false;
        let code = loop {
            while live.lines.try_recv().is_ok() {}
            if let Ok(Some(code)) = live.child.try_exit() {
                self.child_gone(true);
                break Some(code);
            }
            if Instant::now() >= deadline {
                forced = true;
                break self.end_child(live.child.as_mut());
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.snap.pid = None;
        self.snap.launch = None;
        self.snap.generation = RunningGeneration::None;
        self.snap.port = None;
        self.snap.last_exit = Some(match (forced, code) {
            (true, _) => LastExit::Forced,
            (false, Some(0)) => LastExit::Graceful,
            (false, Some(code)) => LastExit::Code(code),
            (false, None) => LastExit::Forced,
        });
        self.set_state(ServerState::Stopped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct Script {
        /// stderr lines, each after its delay from the moment the child runs (is resumed).
        lines: Vec<(u64, &'static str)>,
        /// Ends by itself with this code after this many ms of running.
        exit: Option<(u64, i32)>,
        honors_stop: bool,
        /// When set, no line is sent until the test sets it to true: the child exists and says
        /// nothing for exactly as long as the test wants, with no timing involved.
        hold: Option<Arc<AtomicBool>>,
        /// The launch itself stops between the creation and its return (the process exists,
        /// suspended, and the supervisor has not reached the commit yet) until the test releases
        /// it: a deterministic point to change things at.
        pause: bool,
        /// Termination does not end it (its exit is never seen).
        unkillable: bool,
        /// Its stderr stays open after its lines until the test sets it to true.
        keep_open: Option<Arc<AtomicBool>>,
        /// Polling it once it runs panics (in the supervisor's thread).
        panic_when_running: bool,
        /// What its notice channel holds from this many ms after it runs (before that: `Waiting`);
        /// `None`: it has no notice channel (Slice 2C-6B).
        notice: Option<(u64, NoticePoll)>,
    }

    impl Script {
        fn held_until(self, release: &Arc<AtomicBool>) -> Self {
            Self {
                hold: Some(Arc::clone(release)),
                ..self
            }
        }
        fn paused(self) -> Self {
            Self {
                pause: true,
                ..self
            }
        }
        fn hanging(self) -> Self {
            Self {
                honors_stop: false,
                ..self
            }
        }
        fn listening(port: u16) -> Self {
            Self {
                lines: vec![(
                    20,
                    Box::leak(
                        format!("memocampus-mcp: listening on http://127.0.0.1:{port}/mcp")
                            .into_boxed_str(),
                    ),
                )],
                exit: None,
                honors_stop: true,
                hold: None,
                pause: false,
                unkillable: false,
                keep_open: None,
                panic_when_running: false,
                notice: None,
            }
        }
        fn noticing(self, after: u64, poll: NoticePoll) -> Self {
            Self {
                notice: Some((after, poll)),
                ..self
            }
        }
        fn refused(line: &'static str) -> Self {
            Self {
                lines: vec![(5, line)],
                exit: Some((15, 2)),
                ..Self::listening(1)
            }
        }
        fn crashing() -> Self {
            Self {
                exit: Some((80, 101)),
                ..Self::listening(8765)
            }
        }
    }

    #[derive(Default)]
    struct Flags {
        launches: AtomicUsize,
        /// Children that were let run.
        resumes: AtomicUsize,
        stop_requests: AtomicUsize,
        terminated: AtomicBool,
        /// Exits of its own (a crash, a refusal) the supervisor has seen.
        exits_seen: AtomicUsize,
        /// Notice channels given up, and polls of one after it was given up (Slice 2C-6B).
        notice_ends: AtomicUsize,
        notice_polls_after_end: AtomicUsize,
    }

    struct FakeChild {
        /// When it was resumed: it runs (and its clock runs) only from then on.
        running: Arc<Mutex<Option<Instant>>>,
        exit: Option<(u64, i32)>,
        honors_stop: bool,
        unkillable: bool,
        panic_when_running: bool,
        stopped: bool,
        killed: bool,
        flags: Arc<Flags>,
        notice: Option<(u64, NoticePoll)>,
        notice_ended: bool,
    }

    impl ManagedChild for FakeChild {
        fn pid(&self) -> u32 {
            4242
        }
        fn resume(&mut self) -> io::Result<()> {
            self.flags.resumes.fetch_add(1, Ordering::SeqCst);
            *self.running.lock().unwrap() = Some(Instant::now());
            Ok(())
        }
        fn try_exit(&mut self) -> io::Result<Option<i32>> {
            if self.killed {
                return Ok(Some(1));
            }
            let Some(born) = *self.running.lock().unwrap() else {
                return Ok(None); // suspended: it does nothing
            };
            if self.panic_when_running {
                panic!("a scripted panic in the supervisor's thread");
            }
            if self.stopped && self.honors_stop {
                return Ok(Some(0));
            }
            if let Some((after, code)) = self.exit {
                if born.elapsed() >= Duration::from_millis(after) {
                    self.flags.exits_seen.fetch_add(1, Ordering::SeqCst);
                    return Ok(Some(code));
                }
            }
            Ok(None)
        }
        fn request_stop(&mut self) -> io::Result<()> {
            self.flags.stop_requests.fetch_add(1, Ordering::SeqCst);
            self.stopped = true;
            Ok(())
        }
        fn terminate(&mut self) -> io::Result<()> {
            self.flags.terminated.store(true, Ordering::SeqCst);
            self.killed = !self.unkillable;
            Ok(())
        }
        fn poll_notice(&mut self) -> NoticePoll {
            if self.notice_ended {
                self.flags
                    .notice_polls_after_end
                    .fetch_add(1, Ordering::SeqCst);
                return NoticePoll::Absent;
            }
            let Some((after, poll)) = &self.notice else {
                return NoticePoll::Absent;
            };
            match *self.running.lock().unwrap() {
                Some(born) if born.elapsed() >= Duration::from_millis(*after) => poll.clone(),
                _ => NoticePoll::Waiting,
            }
        }
        fn end_notice(&mut self) {
            self.notice_ended = true;
            self.flags.notice_ends.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The test's side of a paused launch: told when a launch is inside, and lets it go on.
    struct Pause {
        entered: Receiver<()>,
        release: Sender<()>,
    }

    impl Pause {
        fn wait_entered(&self) {
            self.entered
                .recv_timeout(Duration::from_secs(5))
                .expect("the launch was reached");
        }
        fn release(&self) {
            self.release.send(()).unwrap();
        }
    }

    struct FakeLauncher {
        scripts: VecDeque<Result<Script, LaunchError>>,
        flags: Arc<Flags>,
        args: Arc<Mutex<Vec<Vec<String>>>>,
        entered: Sender<()>,
        release: Receiver<()>,
    }

    impl Launcher for FakeLauncher {
        fn launch(&mut self, spec: &LaunchSpec) -> Result<Launched, LaunchError> {
            self.flags.launches.fetch_add(1, Ordering::SeqCst);
            self.flags.terminated.store(false, Ordering::SeqCst);
            self.args.lock().unwrap().push(
                spec.args
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            let script = self
                .scripts
                .pop_front()
                .expect("a script for this launch")?;
            let running = Arc::new(Mutex::new(None::<Instant>));
            let (send, lines) = mpsc::channel();
            let to_send = script.lines.clone();
            let hold = script.hold.clone();
            let keep_open = script.keep_open.clone();
            let ran = Arc::clone(&running);
            thread::spawn(move || {
                // Says nothing before it runs.
                let until = Instant::now() + Duration::from_secs(30);
                while ran.lock().unwrap().is_none() {
                    if Instant::now() >= until {
                        return;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                if let Some(hold) = hold {
                    while !hold.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                let mut last = 0;
                for (at, line) in to_send {
                    thread::sleep(Duration::from_millis(at.saturating_sub(last)));
                    last = at;
                    let _ = send.send(line.to_owned());
                }
                if let Some(open) = keep_open {
                    let until = Instant::now() + Duration::from_secs(10);
                    while !open.load(Ordering::SeqCst) && Instant::now() < until {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                drop(send);
            });
            if script.pause {
                let _ = self.entered.send(());
                let _ = self.release.recv_timeout(Duration::from_secs(10));
            }
            Ok(Launched {
                child: Box::new(FakeChild {
                    running,
                    exit: script.exit,
                    honors_stop: script.honors_stop,
                    unkillable: script.unkillable,
                    panic_when_running: script.panic_when_running,
                    stopped: false,
                    killed: false,
                    flags: Arc::clone(&self.flags),
                    notice: script.notice.clone(),
                    notice_ended: false,
                }),
                lines,
            })
        }
    }

    struct Rig {
        supervisor: Supervisor,
        flags: Arc<Flags>,
        history: Arc<Mutex<Vec<ServerState>>>,
        args: Arc<Mutex<Vec<Vec<String>>>>,
        pause: Pause,
    }

    /// One instance's arguments, as `settings::Instance::server_args` makes them (abridged).
    fn spec() -> LaunchSpec {
        LaunchSpec {
            args: vec!["--listen".into(), "127.0.0.1:8765".into()],
        }
    }

    fn fast() -> Timings {
        Timings {
            start_timeout: Duration::from_millis(300),
            stop_timeout: Duration::from_millis(200),
            kill_wait: Duration::from_millis(100),
            poll: Duration::from_millis(5),
        }
    }

    fn rig_with(
        scripts: Vec<Result<Script, LaunchError>>,
        settings: SpecSource,
        policy: RestartPolicy,
    ) -> Rig {
        rig_timed(scripts, settings, policy, fast())
    }

    fn rig_timed(
        scripts: Vec<Result<Script, LaunchError>>,
        settings: SpecSource,
        policy: RestartPolicy,
        timings: Timings,
    ) -> Rig {
        let flags = Arc::new(Flags::default());
        let args = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&history);
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let supervisor = Supervisor::spawn(
            Box::new(FakeLauncher {
                scripts: scripts.into(),
                flags: Arc::clone(&flags),
                args: Arc::clone(&args),
                entered: entered_tx,
                release: release_rx,
            }),
            settings,
            timings,
            policy,
            Box::new(move |snapshot| {
                let mut history = recorded.lock().unwrap();
                if history.last() != Some(&snapshot.state) {
                    history.push(snapshot.state.clone());
                }
            }),
        );
        Rig {
            supervisor,
            flags,
            history,
            args,
            pause: Pause { entered, release },
        }
    }

    fn rig(scripts: Vec<Result<Script, LaunchError>>) -> Rig {
        rig_with(
            scripts,
            Box::new(|| Ok(spec())),
            RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(10)]),
        )
    }

    fn wait_for(rig: &Rig, what: &str, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = rig.supervisor.snapshot();
            if condition(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < until,
                "timed out waiting for {what}: {snapshot:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn is_error(snapshot: &Snapshot) -> bool {
        matches!(snapshot.state, ServerState::Error(_))
    }

    #[test]
    fn running_is_reached_only_after_the_server_says_it_is_listening() {
        // The child is held back until the test lets it speak, so "it has said nothing yet" does
        // not depend on how fast this machine is (it used to be a fixed 8 ms sleep).
        let release = Arc::new(AtomicBool::new(false));
        // A start timeout far beyond the test's own pauses: a starved machine must not turn the
        // held silence into a timeout.
        let rig = rig_timed(
            vec![Ok(Script::listening(8765).held_until(&release))],
            Box::new(|| Ok(spec())),
            RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(10)]),
            Timings {
                start_timeout: Duration::from_secs(20),
                ..fast()
            },
        );
        rig.supervisor.send(Command::Start);
        // `Starting` is reported before the child's pid is known: wait for both.
        let starting = wait_for(&rig, "a started child", |s| {
            s.state == ServerState::Starting && s.pid.is_some()
        });
        assert_eq!(starting.pid, Some(4242), "the child exists");
        // Silence for a while (longer than the 20 ms the line would take) changes nothing.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(rig.supervisor.snapshot().state, ServerState::Starting);
        release.store(true, Ordering::SeqCst);
        let up = wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(up.port, Some(8765));
        assert_eq!(up.pid, Some(4242));
        // The vault is not claimed ready just because the socket is up.
        assert_eq!(up.vault, VaultStatus::Unknown);
        assert_eq!(
            *rig.history.lock().unwrap(),
            [ServerState::Starting, ServerState::Running]
        );
    }

    #[test]
    fn an_unpublished_vault_is_an_error_with_its_code_and_is_never_retried() {
        let rig = rig(vec![
            Ok(Script::refused(
                "memocampus-mcp: vault refused: vault_publication_pending",
            )),
            Ok(Script::listening(1)),
        ]);
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "error", is_error);
        assert_eq!(
            error.state,
            ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into()))
        );
        assert_eq!(
            error.vault,
            VaultStatus::Refused("vault_publication_pending".into())
        );
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            rig.flags.launches.load(Ordering::SeqCst),
            1,
            "no automatic retry"
        );
        assert!(is_error(&rig.supervisor.snapshot()));
        // The user starts again once the vault is published: that is a new attempt, vault unknown.
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(rig.supervisor.snapshot().vault, VaultStatus::Unknown);
    }

    #[test]
    fn a_port_in_use_is_an_error_and_no_other_port_is_tried() {
        let rig = rig(vec![
            Ok(Script::refused(
                "memocampus-mcp: cannot listen: address_in_use",
            )),
            Ok(Script::listening(1)),
        ]);
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "error", is_error);
        assert_eq!(error.state, ServerState::Error(ErrorKind::PortInUse));
        thread::sleep(Duration::from_millis(150));
        assert_eq!(rig.flags.launches.load(Ordering::SeqCst), 1);
        // The arguments never named another port than the setting.
        assert!(rig
            .args
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|a| a == "127.0.0.1:8765"));
        assert!(!rig
            .args
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|a| a == "127.0.0.1:0"));
    }

    #[test]
    fn a_refusal_without_a_reason_is_still_an_error_and_not_a_crash() {
        let mut script = Script::refused("memocampus-mcp: something unclassified");
        script.exit = Some((15, 2));
        let rig = rig(vec![Ok(script)]);
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "error", is_error);
        assert_eq!(
            error.state,
            ServerState::Error(ErrorKind::StartRefused(None))
        );
        assert_eq!(error.restarts, 0);
    }

    #[test]
    fn a_crash_is_retried_a_bounded_number_of_times_and_then_it_gives_up() {
        let rig = rig(vec![
            Ok(Script::crashing()),
            Ok(Script::crashing()),
            Ok(Script::crashing()),
            Ok(Script::crashing()),
            Ok(Script::crashing()),
        ]);
        rig.supervisor.send(Command::Start);
        let end = wait_for(&rig, "crash loop", |s| {
            s.state == ServerState::Error(ErrorKind::CrashLoop)
        });
        assert_eq!(end.restarts, 3);
        thread::sleep(Duration::from_millis(200));
        // First start plus three restarts: not one more.
        assert_eq!(rig.flags.launches.load(Ordering::SeqCst), 4);
        assert_eq!(
            rig.supervisor.snapshot().state,
            ServerState::Error(ErrorKind::CrashLoop)
        );
        // The history shows the crashes that were going to be retried.
        assert!(rig.history.lock().unwrap().iter().any(|s| matches!(
            s,
            ServerState::Error(ErrorKind::Crashed {
                exit: Some(101),
                will_restart: true
            })
        )));
    }

    #[test]
    fn a_user_start_after_a_crash_loop_begins_afresh() {
        let rig = rig_with(
            vec![
                Ok(Script::crashing()),
                Ok(Script::crashing()),
                Ok(Script::listening(8765)),
            ],
            Box::new(|| Ok(spec())),
            RestartPolicy::new(1, Duration::from_secs(60), vec![Duration::from_millis(10)]),
        );
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "crash loop", |s| {
            s.state == ServerState::Error(ErrorKind::CrashLoop)
        });
        rig.supervisor.send(Command::Start);
        let up = wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(up.restarts, 0);
    }

    #[test]
    fn a_stop_asks_over_the_channel_and_does_not_terminate_a_child_that_obeys() {
        let rig = rig(vec![Ok(Script::listening(8765))]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        rig.supervisor.send(Command::Stop);
        let stopped = wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        assert_eq!(stopped.last_exit, Some(LastExit::Graceful));
        assert_eq!(rig.flags.stop_requests.load(Ordering::SeqCst), 1);
        assert!(!rig.flags.terminated.load(Ordering::SeqCst));
        assert_eq!(stopped.pid, None);
        assert_eq!(stopped.port, None);
        assert!(rig.history.lock().unwrap().contains(&ServerState::Stopping));
    }

    #[test]
    fn a_child_that_ignores_the_stop_is_terminated_after_the_timeout() {
        let mut script = Script::listening(8765);
        script.honors_stop = false;
        let rig = rig(vec![Ok(script)]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        let began = Instant::now();
        rig.supervisor.send(Command::Stop);
        let stopped = wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        assert!(
            began.elapsed() >= Duration::from_millis(200),
            "waited for the timeout"
        );
        assert_eq!(stopped.last_exit, Some(LastExit::Forced));
        assert!(rig.flags.terminated.load(Ordering::SeqCst));
    }

    #[test]
    fn a_server_that_never_says_it_is_listening_is_an_error_and_is_ended() {
        let rig = rig(vec![Ok(Script {
            lines: vec![],
            ..Script::listening(1)
        })]);
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "start timeout", is_error);
        assert_eq!(error.state, ServerState::Error(ErrorKind::StartTimeout));
        assert!(!rig.history.lock().unwrap().contains(&ServerState::Running));
        assert_eq!(rig.flags.stop_requests.load(Ordering::SeqCst), 1);
        assert_eq!(error.pid, None);
    }

    #[test]
    fn bad_settings_never_start_a_server_on_guessed_values() {
        let good = Arc::new(AtomicBool::new(false));
        let switch = Arc::clone(&good);
        let rig = rig_with(
            vec![Ok(Script::listening(8765))],
            Box::new(move || {
                if switch.load(Ordering::SeqCst) {
                    Ok(spec())
                } else {
                    Err(ErrorKind::SettingsInvalid("settings_invalid_json".into()))
                }
            }),
            RestartPolicy::standard(),
        );
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "error", is_error);
        assert_eq!(
            error.state,
            ServerState::Error(ErrorKind::SettingsInvalid("settings_invalid_json".into()))
        );
        assert_eq!(rig.flags.launches.load(Ordering::SeqCst), 0);
        // Fixed, and started again: the settings are read again.
        good.store(true, Ordering::SeqCst);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(rig.flags.launches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_missing_executable_is_an_error_and_is_not_retried() {
        let rig = rig(vec![
            Err(LaunchError::ExeMissing),
            Err(LaunchError::ExeMissing),
        ]);
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "error", is_error);
        assert_eq!(error.state, ServerState::Error(ErrorKind::McpMissing));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(rig.flags.launches.load(Ordering::SeqCst), 1);
        let failed = rig_with(
            vec![Err(LaunchError::Failed)],
            Box::new(|| Ok(spec())),
            RestartPolicy::standard(),
        );
        failed.supervisor.send(Command::Start);
        assert_eq!(
            wait_for(&failed, "error", is_error).state,
            ServerState::Error(ErrorKind::LaunchFailed)
        );
    }

    #[test]
    fn restart_stops_the_running_server_and_starts_a_new_one() {
        let rig = rig(vec![
            Ok(Script::listening(8765)),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        rig.supervisor.send(Command::Restart);
        let until = Instant::now() + Duration::from_secs(5);
        while rig.flags.launches.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
        wait_for(&rig, "running again", |s| s.state == ServerState::Running);
        assert_eq!(rig.flags.stop_requests.load(Ordering::SeqCst), 1);
        let history = rig.history.lock().unwrap().clone();
        assert_eq!(
            history,
            [
                ServerState::Starting,
                ServerState::Running,
                ServerState::Stopping,
                ServerState::Stopped,
                ServerState::Starting,
                ServerState::Running
            ]
        );
    }

    #[test]
    fn stop_acknowledges_an_error_and_dropping_the_supervisor_stops_the_child() {
        let rig = rig(vec![Ok(Script::refused(
            "memocampus-mcp: cannot listen: address_in_use",
        ))]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "error", is_error);
        rig.supervisor.send(Command::Stop);
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);

        let rig = rig_with(
            vec![Ok(Script::listening(8765))],
            Box::new(|| Ok(spec())),
            RestartPolicy::standard(),
        );
        let flags = Arc::clone(&rig.flags);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        drop(rig);
        assert_eq!(flags.stop_requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_unexpected_end_of_a_running_server_is_reported_not_hidden() {
        let rig = rig_with(
            vec![Ok(Script::crashing())],
            Box::new(|| Ok(spec())),
            RestartPolicy::new(0, Duration::from_secs(60), vec![Duration::from_millis(10)]),
        );
        rig.supervisor.send(Command::Start);
        let end = wait_for(&rig, "error", is_error);
        assert_eq!(end.state, ServerState::Error(ErrorKind::CrashLoop));
        assert_eq!(end.last_exit, Some(LastExit::Code(101)));
        assert_eq!(end.pid, None);
    }

    // ---- Review round 1, F-04: the stop and quit intents against starts in flight. ----

    fn launches(rig: &Rig) -> usize {
        rig.flags.launches.load(Ordering::SeqCst)
    }

    fn resumes(rig: &Rig) -> usize {
        rig.flags.resumes.load(Ordering::SeqCst)
    }

    /// Waits until the supervisor's thread has ended (it took the quit).
    fn ended(rig: Rig) -> Rig {
        let until = Instant::now() + Duration::from_secs(5);
        while !rig.supervisor.is_finished() {
            assert!(Instant::now() < until, "the supervisor ended");
            thread::sleep(Duration::from_millis(5));
        }
        rig
    }

    #[test]
    fn a_stop_sent_while_a_restart_is_stopping_the_old_server_starts_nothing_after_it() {
        // The old server ignores the stop request, so the restart's stop takes the whole stop
        // timeout: the Stop arrives in the middle of it, deterministically (state Stopping).
        let rig = rig(vec![
            Ok(Script::listening(8765).hanging()),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        rig.supervisor.send(Command::Restart);
        wait_for(&rig, "the restart's stop", |s| {
            s.state == ServerState::Stopping
        });
        rig.supervisor.send(Command::Stop);
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            launches(&rig),
            1,
            "the restart's start was older than the stop"
        );
        assert_eq!(rig.supervisor.snapshot().state, ServerState::Stopped);
        // A new, explicit Start is the newest intent: it starts.
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running again", |s| s.state == ServerState::Running);
        assert_eq!(launches(&rig), 2);
    }

    #[test]
    fn a_quit_sent_while_a_restart_is_stopping_the_old_server_starts_nothing_and_stops_once() {
        let rig = rig(vec![
            Ok(Script::listening(8765).hanging()),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        rig.supervisor.send(Command::Restart);
        wait_for(&rig, "the restart's stop", |s| {
            s.state == ServerState::Stopping
        });
        rig.supervisor.request_quit();
        let rig = ended(rig);
        assert_eq!(launches(&rig), 1, "no second child after the quit");
        assert_eq!(
            rig.flags.stop_requests.load(Ordering::SeqCst),
            1,
            "the quit did not stop a second time"
        );
        assert!(!rig.history.lock().unwrap()[3..].contains(&ServerState::Starting));
    }

    #[test]
    fn a_quit_between_the_creation_and_the_commit_never_lets_the_child_run() {
        let rig = rig(vec![Ok(Script::listening(8765).paused())]);
        rig.supervisor.send(Command::Start);
        // The process exists, suspended; the supervisor is inside the launch.
        rig.pause.wait_entered();
        rig.supervisor.request_quit();
        rig.pause.release();
        let rig = ended(rig);
        assert_eq!(launches(&rig), 1);
        assert_eq!(resumes(&rig), 0, "never resumed: it never ran");
        assert!(
            rig.flags.terminated.load(Ordering::SeqCst),
            "and it was ended"
        );
        assert!(!rig.history.lock().unwrap().contains(&ServerState::Running));
        assert!(rig.supervisor.tracker().settled());
    }

    #[test]
    fn a_stop_between_the_creation_and_the_commit_never_lets_the_child_run() {
        let rig = rig(vec![
            Ok(Script::listening(8765).paused()),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        rig.pause.wait_entered();
        rig.supervisor.send(Command::Stop);
        rig.pause.release();
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(resumes(&rig), 0);
        assert!(rig.flags.terminated.load(Ordering::SeqCst));
        assert_eq!(rig.supervisor.snapshot().pid, None);
        // Stop is not Quit: a new Start works normally.
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(resumes(&rig), 1);
    }

    #[test]
    fn a_source_that_withdraws_at_the_commit_ends_the_child_before_it_ran() {
        struct Withdrawing;
        impl LaunchSource for Withdrawing {
            fn prepare(&mut self) -> Result<Prepared, Discard> {
                Ok(Prepared {
                    spec: spec(),
                    ticket: 1,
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
        let rig = rig_with(
            vec![Ok(Script::listening(8765))],
            Box::new(Withdrawing),
            RestartPolicy::standard(),
        );
        rig.supervisor.send(Command::Start);
        let error = wait_for(&rig, "refused", is_error);
        assert_eq!(
            error.state,
            ServerState::Error(ErrorKind::Held("instance_target_changed".into()))
        );
        assert_eq!(launches(&rig), 1);
        assert_eq!(resumes(&rig), 0);
        assert!(rig.flags.terminated.load(Ordering::SeqCst));
        assert_eq!(error.pid, None);
    }

    #[test]
    fn a_quit_during_the_back_off_after_a_crash_restarts_nothing() {
        let rig = rig_with(
            vec![Ok(Script::crashing()), Ok(Script::listening(8765))],
            Box::new(|| Ok(spec())),
            RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(400)]),
        );
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "the back-off", |s| {
            matches!(
                s.state,
                ServerState::Error(ErrorKind::Crashed {
                    will_restart: true,
                    ..
                })
            )
        });
        rig.supervisor.request_quit();
        let rig = ended(rig);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(launches(&rig), 1, "the pending restart was not carried out");
    }

    #[test]
    fn starts_and_restarts_queued_before_a_quit_are_not_carried_out() {
        // The supervisor is held inside the first launch; meanwhile old starts pile up in the
        // queue, then the quit is sent behind them.
        let rig = rig(vec![
            Ok(Script::listening(8765).paused()),
            Ok(Script::listening(8765)),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        rig.pause.wait_entered();
        for command in [
            Command::Start,
            Command::Restart,
            Command::Start,
            Command::Restart,
        ] {
            rig.supervisor.send(command);
        }
        rig.supervisor.request_quit();
        rig.pause.release();
        let rig = ended(rig);
        assert_eq!(launches(&rig), 1, "none of the queued starts ran");
        assert_eq!(resumes(&rig), 0, "and the one in flight never ran");
    }

    #[test]
    fn starts_queued_before_a_stop_are_older_than_it_and_one_after_it_is_not() {
        let rig = rig(vec![
            Ok(Script::listening(8765).paused()),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        rig.pause.wait_entered();
        // Queued in this order: an old Restart, the Stop, a new Start.
        rig.supervisor.send(Command::Restart);
        rig.supervisor.send(Command::Stop);
        rig.supervisor.send(Command::Start);
        rig.pause.release();
        wait_for(&rig, "running (the newest intent)", |s| {
            s.state == ServerState::Running
        });
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            launches(&rig),
            2,
            "the first was withdrawn, the last one started"
        );
        assert_eq!(resumes(&rig), 1);
    }

    #[test]
    fn after_the_quit_nothing_starts_again() {
        let rig = rig(vec![Ok(Script::listening(8765))]);
        rig.supervisor.request_quit();
        rig.supervisor.send(Command::Start);
        rig.supervisor.send(Command::Restart);
        let rig = ended(rig);
        assert_eq!(launches(&rig), 0);
    }

    #[test]
    fn a_stop_during_the_back_off_cancels_the_restart_and_halt_keeps_the_error() {
        let crashed_pending = |s: &Snapshot| {
            matches!(
                s.state,
                ServerState::Error(ErrorKind::Crashed {
                    will_restart: true,
                    ..
                })
            )
        };
        let policy =
            || RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(300)]);
        // The user's Stop: cancelled and acknowledged.
        let rig = rig_with(
            vec![Ok(Script::crashing()), Ok(Script::listening(8765))],
            Box::new(|| Ok(spec())),
            policy(),
        );
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "the back-off", crashed_pending);
        rig.supervisor.send(Command::Stop);
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        thread::sleep(Duration::from_millis(450));
        assert_eq!(launches(&rig), 1);
        // Stop All's Halt: cancelled, and the crash stays shown.
        let rig = rig_with(
            vec![Ok(Script::crashing()), Ok(Script::listening(8765))],
            Box::new(|| Ok(spec())),
            policy(),
        );
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "the back-off", crashed_pending);
        rig.supervisor.send(Command::Halt);
        wait_for(&rig, "no longer pending", |s| !crashed_pending(s));
        thread::sleep(Duration::from_millis(450));
        assert_eq!(launches(&rig), 1);
        assert_eq!(
            rig.supervisor.snapshot().state,
            ServerState::Error(ErrorKind::Crashed {
                exit: Some(101),
                will_restart: false
            })
        );
    }

    #[test]
    fn halt_keeps_a_refusal_shown_and_stop_acknowledges_it() {
        let rig = rig(vec![Ok(Script::refused(
            "memocampus-mcp: cannot listen: address_in_use",
        ))]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "error", is_error);
        rig.supervisor.send(Command::Halt);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            rig.supervisor.snapshot().state,
            ServerState::Error(ErrorKind::PortInUse)
        );
        rig.supervisor.send(Command::Stop);
        wait_for(&rig, "acknowledged", |s| s.state == ServerState::Stopped);
    }

    #[test]
    fn a_restart_of_a_server_that_does_not_run_is_not_a_start() {
        let rig = rig(vec![
            Ok(Script::listening(8765)),
            Ok(Script::listening(8765)),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        rig.supervisor.send(Command::Stop);
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        rig.supervisor.send(Command::Restart);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(launches(&rig), 1);
        assert_eq!(rig.supervisor.snapshot().state, ServerState::Stopped);
    }

    #[test]
    fn the_tracker_tells_a_confirmed_end_from_one_that_could_not_be_confirmed() {
        // A child that obeys: once the thread ended, settled.
        let obeys = rig(vec![Ok(Script::listening(8765))]);
        obeys.supervisor.send(Command::Start);
        wait_for(&obeys, "running", |s| s.state == ServerState::Running);
        let tracker = obeys.supervisor.tracker();
        assert!(!tracker.settled(), "a child runs");
        obeys.supervisor.request_quit();
        let first = ended(obeys);
        assert!(tracker.settled());
        drop(first);
        // A child whose exit is never seen, even after it was terminated: never settled.
        let lost = rig(vec![Ok(Script {
            unkillable: true,
            ..Script::listening(8765).hanging()
        })]);
        lost.supervisor.send(Command::Start);
        wait_for(&lost, "running", |s| s.state == ServerState::Running);
        let tracker = lost.supervisor.tracker();
        lost.supervisor.request_quit();
        let rig = ended(lost);
        assert!(tracker.lost_a_child());
        assert!(!tracker.settled());
        assert_eq!(rig.supervisor.snapshot().last_exit, Some(LastExit::Forced));
    }

    // ---- Review round 2 ----

    #[test]
    fn a_quit_sent_while_a_crash_is_being_read_is_not_undone_by_the_restart_it_schedules() {
        // Section 10: the child crashes; while the supervisor reads what it printed last (its
        // stderr is still open), a Start and the quit are sent. The restart the crash then schedules
        // is decided under the quit's stop count, so only the quit itself keeps it from starting:
        // the Start gives the loop one more turn, in which the (immediate) restart is due before
        // the Quit command is taken.
        let close = Arc::new(AtomicBool::new(false));
        let rig = rig_with(
            vec![
                Ok(Script {
                    keep_open: Some(Arc::clone(&close)),
                    ..Script::crashing()
                }),
                Ok(Script::listening(8765)),
            ],
            Box::new(|| Ok(spec())),
            RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::ZERO]),
        );
        rig.supervisor.send(Command::Start);
        let until = Instant::now() + Duration::from_secs(5);
        while rig.flags.exits_seen.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < until, "the crash was seen");
            thread::sleep(Duration::from_millis(1));
        }
        // The supervisor is inside the crash handling now, reading the still open stderr.
        rig.supervisor.send(Command::Start);
        rig.supervisor.request_quit();
        close.store(true, Ordering::SeqCst);
        let rig = ended(rig);
        assert_eq!(launches(&rig), 1, "nothing started after the quit");
    }

    #[test]
    fn finish_by_tells_a_clean_end_from_an_unconfirmed_one_a_panic_and_a_timeout() {
        let clean = rig(vec![Ok(Script::listening(8765))]);
        clean.supervisor.send(Command::Start);
        wait_for(&clean, "running", |s| s.state == ServerState::Running);
        let deadline = || Instant::now() + Duration::from_secs(5);
        assert_eq!(clean.supervisor.finish_by(deadline()), Finish::Clean);

        let lost = rig(vec![Ok(Script {
            unkillable: true,
            ..Script::listening(8765).hanging()
        })]);
        lost.supervisor.send(Command::Start);
        wait_for(&lost, "running", |s| s.state == ServerState::Running);
        assert_eq!(
            lost.supervisor.finish_by(deadline()),
            Finish::ChildUnconfirmed
        );

        let slow = rig(vec![Ok(Script::listening(8765).hanging())]);
        slow.supervisor.send(Command::Start);
        wait_for(&slow, "running", |s| s.state == ServerState::Running);
        // Its stop takes the stop timeout (200 ms): a deadline before that is missed.
        assert_eq!(
            slow.supervisor
                .finish_by(Instant::now() + Duration::from_millis(20)),
            Finish::TimedOut
        );

        let panics = rig(vec![Ok(Script {
            panic_when_running: true,
            ..Script::listening(8765)
        })]);
        let tracker = panics.supervisor.tracker();
        panics.supervisor.send(Command::Start);
        let until = Instant::now() + Duration::from_secs(5);
        while !panics.supervisor.is_finished() {
            assert!(Instant::now() < until, "the thread panicked");
            thread::sleep(Duration::from_millis(5));
        }
        // NEW-3: it panicked while it owned a running child: lost for good, never settled.
        assert!(tracker.lost_a_child());
        assert!(!tracker.settled());
        assert_eq!(panics.supervisor.finish_by(deadline()), Finish::Panicked);
        assert!(!tracker.settled());
    }

    #[test]
    fn a_stop_sent_during_the_commit_is_either_before_the_resume_or_ends_the_running_child() {
        // 11.2: the commit and the resume happen under the intent lock; a Stop sent from another
        // thread while the commit is in progress is queued after the resume and ends the child.
        struct Slow(
            Arc<Mutex<Option<mpsc::Sender<()>>>>,
            Arc<Mutex<mpsc::Receiver<()>>>,
        );
        impl LaunchSource for Slow {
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
                if let Some(entered) = self.0.lock().unwrap().take() {
                    let _ = entered.send(());
                    let _ = self.1.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
                resume()?;
                Ok(LaunchId::UNRECORDED)
            }
        }
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let rig = rig_with(
            vec![Ok(Script::listening(8765))],
            Box::new(Slow(
                Arc::new(Mutex::new(Some(entered_tx))),
                Arc::new(Mutex::new(release_rx)),
            )),
            RestartPolicy::standard(),
        );
        rig.supervisor.send(Command::Start);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        // Sent while the commit holds the intent lock: it waits for the resume.
        let supervisor = &rig.supervisor;
        thread::scope(|scope| {
            let sending = scope.spawn(|| supervisor.send(Command::Stop));
            thread::sleep(Duration::from_millis(50));
            assert!(
                !sending.is_finished(),
                "the Stop waits for the commit to finish"
            );
            release.send(()).unwrap();
            sending.join().unwrap();
        });
        assert_eq!(resumes(&rig), 1, "the start was committed first");
        wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        assert_eq!(
            rig.flags.stop_requests.load(Ordering::SeqCst),
            1,
            "and then stopped"
        );
        assert_eq!(rig.supervisor.snapshot().pid, None);
    }

    // --- Slice 2C-6B: the generation a child says it pinned.

    const G1: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    const G2: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    /// A source that names every start it commits with a new number, as the instance manager does.
    struct Numbered(Arc<AtomicUsize>);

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
            let number = self.0.fetch_add(1, Ordering::SeqCst) as u64 + 1;
            Ok(LaunchId {
                incarnation: 7,
                number,
            })
        }
    }

    fn numbered(scripts: Vec<Result<Script, LaunchError>>) -> Rig {
        rig_with(
            scripts,
            Box::new(Numbered(Arc::default())),
            RestartPolicy::new(3, Duration::from_secs(60), vec![Duration::from_millis(10)]),
        )
    }

    fn launch(number: u64) -> LaunchId {
        LaunchId {
            incarnation: 7,
            number,
        }
    }

    #[test]
    fn a_childs_notice_is_its_own_starts_generation_and_is_never_replaced() {
        let rig = numbered(vec![Ok(
            Script::listening(8765).noticing(30, NoticePoll::Generation(G1.into()))
        )]);
        rig.supervisor.send(Command::Start);
        let up = wait_for(&rig, "the generation", |s| {
            matches!(s.generation, RunningGeneration::Confirmed { .. })
        });
        assert_eq!(up.launch, Some(launch(1)));
        assert_eq!(
            up.generation,
            RunningGeneration::Confirmed {
                launch: launch(1),
                generation: G1.into()
            }
        );
        assert_eq!(up.generation.of(up.launch), Some(G1));
        // Taken once: the channel is given up and never looked at again.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(rig.flags.notice_ends.load(Ordering::SeqCst), 1);
        assert_eq!(rig.flags.notice_polls_after_end.load(Ordering::SeqCst), 0);
        let later = rig.supervisor.snapshot();
        assert_eq!(later.generation, up.generation);
        assert_eq!(later.state, ServerState::Running);
        // A stop takes it away with the child.
        rig.supervisor.send(Command::Stop);
        let stopped = wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        assert_eq!(stopped.generation, RunningGeneration::None);
        assert_eq!(stopped.generation.of(Some(launch(1))), None);
    }

    #[test]
    fn an_invalid_absent_or_late_notice_leaves_the_start_unverified_and_running() {
        for (name, poll) in [
            ("invalid", NoticePoll::Invalid),
            ("absent", NoticePoll::Absent),
            ("never", NoticePoll::Waiting),
        ] {
            let rig = numbered(vec![Ok(Script::listening(8765).noticing(0, poll))]);
            rig.supervisor.send(Command::Start);
            wait_for(&rig, "running", |s| s.state == ServerState::Running);
            // Past the start's budget (300 ms here): given up, whatever it was.
            wait_for(&rig, "the notice given up", |_| {
                rig.flags.notice_ends.load(Ordering::SeqCst) == 1
            });
            thread::sleep(Duration::from_millis(50));
            let shot = rig.supervisor.snapshot();
            assert_eq!(shot.state, ServerState::Running, "{name}");
            assert_eq!(
                shot.generation,
                RunningGeneration::Unverified(launch(1)),
                "{name}"
            );
            assert_eq!(shot.generation.of(shot.launch), None, "{name}");
            assert_eq!(
                rig.flags.notice_polls_after_end.load(Ordering::SeqCst),
                0,
                "{name}"
            );
        }
    }

    #[test]
    fn a_notice_that_never_comes_neither_delays_running_nor_a_stop() {
        // Awaited for 5 s here: Running is reached while it is still awaited (not given up yet).
        let patient = || Timings {
            start_timeout: Duration::from_secs(5),
            ..fast()
        };
        let waiting = || vec![Ok(Script::listening(8765).noticing(0, NoticePoll::Waiting))];
        let rig = rig_timed(
            waiting(),
            Box::new(Numbered(Arc::default())),
            RestartPolicy::standard(),
            patient(),
        );
        rig.supervisor.send(Command::Start);
        let up = wait_for(&rig, "running", |s| s.state == ServerState::Running);
        assert_eq!(up.generation, RunningGeneration::Unverified(launch(1)));
        assert_eq!(
            rig.flags.notice_ends.load(Ordering::SeqCst),
            0,
            "running before the notice was given up"
        );
        // Stopped while the notice is still awaited: nothing waits for it.
        rig.supervisor.send(Command::Stop);
        let stopped = wait_for(&rig, "stopped", |s| s.state == ServerState::Stopped);
        assert_eq!(stopped.last_exit, Some(LastExit::Graceful));
        assert_eq!(stopped.generation, RunningGeneration::None);
        // And a quit while it is awaited ends the supervisor well before the notice's budget.
        let rig = rig_timed(
            waiting(),
            Box::new(Numbered(Arc::default())),
            RestartPolicy::standard(),
            patient(),
        );
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "running", |s| s.state == ServerState::Running);
        let began = Instant::now();
        assert_eq!(
            rig.supervisor
                .finish_by(Instant::now() + Duration::from_secs(5)),
            Finish::Clean
        );
        assert!(began.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_restart_or_a_crash_never_carries_a_generation_to_the_next_start() {
        // Restart: the second child says its own, later; until then the new start is unverified.
        let rig = numbered(vec![
            Ok(Script::listening(8765).noticing(0, NoticePoll::Generation(G1.into()))),
            Ok(Script::listening(8765).noticing(250, NoticePoll::Generation(G2.into()))),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "the first generation", |s| {
            s.generation.of(s.launch) == Some(G1)
        });
        rig.supervisor.send(Command::Restart);
        let second = wait_for(&rig, "the second start", |s| s.launch == Some(launch(2)));
        assert_eq!(second.generation, RunningGeneration::Unverified(launch(2)));
        assert_eq!(second.generation.of(second.launch), None);
        assert_eq!(second.generation.of(Some(launch(1))), None);
        let confirmed = wait_for(&rig, "the second generation", |s| {
            s.generation.of(s.launch).is_some()
        });
        assert_eq!(
            confirmed.generation,
            RunningGeneration::Confirmed {
                launch: launch(2),
                generation: G2.into()
            }
        );
        // A crash: gone with the child, and the restart after it begins unverified again.
        let rig = numbered(vec![
            Ok(Script::crashing().noticing(0, NoticePoll::Generation(G1.into()))),
            Ok(Script::listening(8765).noticing(10_000, NoticePoll::Generation(G2.into()))),
        ]);
        rig.supervisor.send(Command::Start);
        wait_for(&rig, "the first generation", |s| {
            s.generation.of(s.launch) == Some(G1)
        });
        let crashed = wait_for(&rig, "the crash", |s| {
            matches!(s.state, ServerState::Error(_))
        });
        assert_eq!(crashed.generation, RunningGeneration::None);
        assert_eq!(crashed.launch, None);
        let again = wait_for(&rig, "the restart", |s| s.launch == Some(launch(2)));
        assert_eq!(again.generation, RunningGeneration::Unverified(launch(2)));
    }

    #[test]
    fn a_refused_start_or_a_child_withdrawn_at_the_commit_has_no_generation() {
        let rig = numbered(vec![Ok(Script::refused(
            "memocampus-mcp: vault refused: vault_publication_pending",
        )
        .noticing(0, NoticePoll::Generation(G1.into())))]);
        rig.supervisor.send(Command::Start);
        let end = wait_for(&rig, "the refusal", |s| {
            matches!(s.state, ServerState::Error(_))
        });
        assert_eq!(end.generation, RunningGeneration::None);
        // Withdrawn at the commit: never resumed, never looked at.
        let rig = rig_with(
            vec![Ok(Script::listening(8765)
                .noticing(0, NoticePoll::Generation(G1.into()))
                .paused())],
            Box::new(Numbered(Arc::default())),
            RestartPolicy::standard(),
        );
        rig.supervisor.send(Command::Start);
        rig.pause.wait_entered();
        rig.supervisor.send(Command::Stop);
        rig.pause.release();
        let end = wait_for(&rig, "stopped", |s| {
            s.state == ServerState::Stopped && launches(&rig) == 1
        });
        assert_eq!(end.generation, RunningGeneration::None);
        assert_eq!(resumes(&rig), 0);
    }
}
