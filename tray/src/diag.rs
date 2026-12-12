//! UI event diagnostics (UAT-06-B2): an observation-only trace of the settings dialog's input,
//! notifications, layout, watch timer and operations queue, written as JSON Lines. Off unless the
//! tray is started with `--diagnostic-ui-events`. An observation flag only: the run's mode
//! (`mode::decide`), registry, settings, approvals, tokens and processes are exactly what they are
//! without it (B2-03).
//!
//! # What it may write
//!
//! An event is a fixed kind and fixed field names with numbers, booleans and fixed words only
//! (`V`): every text in an event is a `&'static str` of this program. No runtime string can be put
//! in one, so no path, URL, token, recovery code, passphrase, key, vault content, edit box text,
//! clipboard content, admin payload or key typed can reach the file. Controls are named by their
//! dialog control id and a fixed class word; a window that is not the dialog's is `-2`, never named.
//!
//! # The session (B2-02)
//!
//! - **Start**: successful only when the log folder is usable (an existing folder that is not a
//!   reparse point, or one made now), the file is new (`create_new`) and the writer thread runs.
//!   Otherwise the diagnostics stay off, the reason is a fixed word (`StartError`), the person is
//!   told (`tell_start_failed`, a message box on its own thread) and the tray runs the same.
//! - **Events**: each gets a sequence number (`seq`, 1, 2, ...) when it is handed to the queue,
//!   immediately before `try_send`. Threads race for numbers, so the file's order may differ from
//!   `seq` order across threads; within one thread it never does. A number that is not in the file
//!   is an event that was lost, counted as `queue_full` (no room in the queue), `over_cap` (the file
//!   reached its cap) or `write_failed` (the file could not be written).
//! - **End** (`finish`): new events are refused first (counted `after_close`), handed-over ones
//!   in flight are waited for (`INFLIGHT_WAIT` at most; not drained in time: `inflight_timeout`),
//!   then the writer writes everything before the close and only then its `session_end` record
//!   with the final counts it alone holds, flushes, and answers whether that worked. The quit
//!   waits `FINISH_WAIT` (300 ms) for that answer: the bound keeps the tray's exit from waiting on
//!   a slow or stuck disk; it guarantees nothing about what is written in it (a large backlog may
//!   not be). Then the process writes the session's **result file** (`<log>.result.json`, made new,
//!   on its own thread, `RESULT_WAIT` at most): the session's identifier and the end as the process
//!   saw it (`complete`, `write_failed`, `timed_out`, `writer_lost`), whether it was drained and
//!   whether the diagnostics had stopped. It is decided by the process, never by the writer: an
//!   end record the writer writes after the wait ran out leaves the result `timed_out` (R2-02). In
//!   all the quit waits about half a second at most. "Written" and "flushed" mean handed to the
//!   system; a power loss may still lose them.
//! - **Stop** (R2-01): a panic of the diagnostics marks the session stopped, with its reason, in
//!   the end record and the result file (even when its own `diag_disabled` event could not be
//!   written); a stopped session is never complete evidence, however little was lost.
//! - **Evidence** (`audit`, `coverage`, R2-03): a session is *complete* only when its log is well
//!   formed (one first event, one end record as the last line, every field of its type, the same
//!   session throughout, every number from 1 to `issued` once and in order within its thread, the
//!   counts adding up and not contradicting `lossless`) and its result file, of the same session,
//!   says it ended completely, drained and not stopped. Without the result file it is
//!   *incomplete* (fail-closed). Whether the observation covered the dialog (its subclasses) is a
//!   second question, `coverage`. The writer keeps room below the cap for its own records, so the
//!   cap never keeps the end record out; a capped session is never lossless.
//!
//! # What it costs when off (B2-04)
//!
//! Every call site is behind `enabled()` (the `diag_event!` and `diag_span!` macros evaluate no
//! argument when off): one relaxed atomic load and a branch per site, no clock, no allocation, no
//! Win32 call. (Test builds also look at a thread-local test sink.)
//!
//! # What it observes and never changes (B2-01, R-4)
//!
//! The Win32 part subclasses the settings dialog and its own child controls only (no global hook,
//! no other program's window). Its procedure records and then returns exactly what the next
//! procedure returns, for every message: nothing is consumed, changed or answered by it. Recording
//! runs inside `catch_unwind`: a panic of the diagnostics turns them off for the rest of the run
//! and the message is still handed on. Calls the diagnostics make themselves that send messages
//! (`WindowFromPoint` sends `WM_NCHITTEST`) are marked (`IN_PROBE`) and not recorded as input.
//!
//! The UI's message loop marks each left mouse button message, keyboard mnemonic (`WM_SYSCHAR`,
//! never its key) and queued `BM_CLICK` it takes for the dialog or one of its controls as one
//! *input* (`input`, a number of this run): where Windows put it, where the confirmation's buttons
//! are, whether each button and every parent up to the dialog is enabled, the capture and the hit
//! test; the subclass then records where it was really delivered, the dialog whether a command came
//! of it, the Access page what it decided, and the UI which administration request followed. Input
//! that Windows hands to a window outside the dialog is not observed (out of scope). A queued
//! message looks the same whether a person or a program caused it: the path is recorded, never
//! claimed to be physical.

use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The command line option that turns it on.
pub const FLAG: &str = "--diagnostic-ui-events";
/// Events waiting for the writer at most; more are dropped (counted).
pub const QUEUE_CAP: usize = 8192;
/// The file's size at most (bytes), the writer's own records included.
pub const FILE_CAP: u64 = 16 * 1024 * 1024;
/// Room below the cap kept for the writer's own records (`log_cap_reached`, `session_end`).
pub const END_ROOM: u64 = 2048;
/// The format's version, in the first line.
pub const FORMAT: u64 = 2;
/// How long the quit waits for the session's end at most.
pub const FINISH_WAIT: Duration = Duration::from_millis(300);
/// How long the end waits for events already being handed over.
pub const INFLIGHT_WAIT: Duration = Duration::from_millis(50);
/// A watch timer tick at least this long is written on its own (microseconds).
pub const SLOW_TICK_US: u64 = 16_000;
/// The watch timer's ticks are summed up every this many ticks.
pub const TICK_SUMMARY_EVERY: u64 = 20;

/// One field's value: never a runtime string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V {
    U(u64),
    I(i64),
    B(bool),
    W(&'static str),
}

/// One event, as the writer gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub seq: u64,
    pub t_us: u64,
    pub thread: u32,
    /// The settings dialog's generation as the UI thread knows it (0: none, or another thread).
    pub gen: u64,
    pub kind: &'static str,
    pub fields: Vec<(&'static str, V)>,
}

impl Event {
    /// The event as one JSON object (no line end).
    pub fn json(&self) -> String {
        let mut out = format!(
            "{{\"seq\":{},\"t_us\":{},\"thread\":{},\"gen\":{},\"kind\":",
            self.seq, self.t_us, self.thread, self.gen
        );
        push_word(&mut out, self.kind);
        push_fields(&mut out, &self.fields);
        out.push('}');
        out
    }
}

/// One of the writer's own records (no `seq`: it is no event, and never lost silently).
fn record_json(kind: &'static str, fields: &[(&'static str, V)]) -> String {
    let mut out = String::from("{\"writer\":true,\"kind\":");
    push_word(&mut out, kind);
    push_fields(&mut out, fields);
    out.push('}');
    out
}

fn push_fields(out: &mut String, fields: &[(&'static str, V)]) {
    for (name, value) in fields {
        out.push(',');
        push_word(out, name);
        out.push(':');
        match value {
            V::U(n) => out.push_str(&n.to_string()),
            V::I(n) => out.push_str(&n.to_string()),
            V::B(b) => out.push_str(if *b { "true" } else { "false" }),
            V::W(word) => push_word(out, word),
        }
    }
}

fn push_word(out: &mut String, word: &str) {
    out.push('"');
    for c in word.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

enum Item {
    Event(Event),
    /// Write out what is buffered; the answer is whether that worked.
    Flush(mpsc::Sender<bool>),
    /// The session's end: everything before it is written, then the end record; the answer is
    /// whether the end record was written and flushed.
    Close(mpsc::Sender<bool>),
}

/// What the sink counts; readable from any thread.
#[derive(Debug, Default)]
pub struct Counters {
    /// Sequence numbers given out (the last one given).
    pub issued: AtomicU64,
    /// Events the queue had no room for.
    pub queue_full: AtomicU64,
    /// Events not written because the file reached its cap.
    pub over_cap: AtomicU64,
    /// Events not written because the file could not be written (or the writer was gone).
    pub write_failed: AtomicU64,
    /// Flushes that failed.
    pub flush_failed: AtomicU64,
    /// Events written.
    pub written: AtomicU64,
    /// Events refused because the session was ending (no number given).
    pub after_close: AtomicU64,
    /// Hand-overs under way (the end waits for them).
    in_flight: AtomicU64,
    /// The end stopped waiting for hand-overs under way.
    inflight_timeout: AtomicBool,
    /// The diagnostics stopped observing before the end (R2-01: a panic of theirs): the log does
    /// not hold what happened after it, so it is never complete evidence.
    pub stopped: AtomicBool,
    /// Why they stopped (a fixed word; "" while they did not).
    pub stop_reason: Mutex<&'static str>,
    /// The session's identifier (R2-02, R2-03): in its first event, its end record and its result
    /// file, so a log and a result are never taken for each other. Not secret: the clock and the
    /// process id.
    pub session: AtomicU64,
}

impl Counters {
    fn stop(&self, reason: &'static str) {
        let mut word = self
            .stop_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if word.is_empty() {
            *word = reason;
        }
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn stop_word(&self) -> &'static str {
        let word = *self
            .stop_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if word.is_empty() {
            "none"
        } else {
            word
        }
    }
}

/// A new session identifier: nanoseconds of the clock mixed with the process id (no secret).
fn new_session_id() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    (nanos ^ (u64::from(std::process::id()) << 40)).max(1)
}

/// Why the diagnostics did not start (a fixed word for the person and the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    /// The log folder could not be made or is not a folder.
    Folder,
    /// The log folder is a reparse point (a link to elsewhere): not written through.
    Reparse,
    /// The log file could not be made new.
    File,
    /// The writer thread could not be started.
    Thread,
    /// They run already.
    AlreadyStarted,
}

impl StartError {
    pub fn word(self) -> &'static str {
        match self {
            StartError::Folder => "log_folder_unusable",
            StartError::Reparse => "log_folder_is_reparse_point",
            StartError::File => "log_file_not_created",
            StartError::Thread => "writer_thread_not_started",
            StartError::AlreadyStarted => "already_started",
        }
    }
}

/// How a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The end record was written and flushed.
    Complete,
    /// The end record could not be written or flushed (or an earlier write failed).
    WriteFailed,
    /// The writer did not answer in time; the file has no end record from this wait.
    TimedOut,
    /// The writer is gone (it ended abnormally).
    WriterLost,
}

impl End {
    pub fn word(self) -> &'static str {
        match self {
            End::Complete => "complete",
            End::WriteFailed => "write_failed",
            End::TimedOut => "timed_out",
            End::WriterLost => "writer_lost",
        }
    }
}

/// Starts the writer's thread (replaceable in tests to make it fail).
pub type Spawn = fn(Box<dyn FnOnce() + Send>) -> io::Result<()>;

fn spawn_thread(work: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("ui-diagnostics".into())
        .spawn(work)
        .map(|_| ())
}

/// A running sink: the queue's sending side and the counters.
pub struct Sink {
    sender: SyncSender<Item>,
    counters: Arc<Counters>,
    start: Instant,
    accepting: AtomicBool,
}

impl Sink {
    /// A sink writing to `path`, made new (an existing file is never written over or appended to).
    pub fn open(path: &Path, queue_cap: usize, file_cap: u64) -> Result<Sink, StartError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|_| StartError::File)?;
        Sink::with_writer(Box::new(file), queue_cap, file_cap, spawn_thread)
    }

    /// A sink writing to `out` through a thread started by `spawn`.
    pub fn with_writer(
        out: Box<dyn Write + Send>,
        queue_cap: usize,
        file_cap: u64,
        spawn: Spawn,
    ) -> Result<Sink, StartError> {
        let (sender, receiver) = mpsc::sync_channel(queue_cap);
        let counters = Arc::new(Counters::default());
        counters.session.store(new_session_id(), Ordering::SeqCst);
        let theirs = Arc::clone(&counters);
        spawn(Box::new(move || {
            run_writer(out, receiver, file_cap, &theirs)
        }))
        .map_err(|_| StartError::Thread)?;
        Ok(Sink {
            sender,
            counters,
            start: Instant::now(),
            accepting: AtomicBool::new(true),
        })
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    pub fn session(&self) -> u64 {
        self.counters.session.load(Ordering::SeqCst)
    }

    /// The session's first event (`seq` 1 when nothing was emitted before it).
    pub fn begin(&self) {
        self.emit(
            "session_start",
            &[
                ("format", V::U(FORMAT)),
                ("session", V::U(self.session())),
                ("pid", V::U(u64::from(std::process::id()))),
                ("queue_cap", V::U(QUEUE_CAP as u64)),
                ("file_cap", V::U(FILE_CAP)),
                ("version", V::W(env!("CARGO_PKG_VERSION"))),
            ],
        );
    }

    /// Hands one event to the writer, never waiting: its number is given here, right before the
    /// hand-over.
    pub fn emit(&self, kind: &'static str, fields: &[(&'static str, V)]) {
        let c = &self.counters;
        c.in_flight.fetch_add(1, Ordering::SeqCst);
        if !self.accepting.load(Ordering::SeqCst) {
            c.after_close.fetch_add(1, Ordering::Relaxed);
            c.in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let seq = c.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let event = Event {
            seq,
            t_us: self.start.elapsed().as_micros() as u64,
            thread: thread_id(),
            gen: GEN.with(Cell::get),
            kind,
            fields: fields.to_vec(),
        };
        match self.sender.try_send(Item::Event(event)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                c.queue_full.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {
                c.write_failed.fetch_add(1, Ordering::Relaxed);
            }
        }
        c.in_flight.fetch_sub(1, Ordering::SeqCst);
    }

    /// Hands `item` over within `deadline` (the queue may be full: tried again until then).
    /// `Err(End::TimedOut)`: no room before the deadline; `Err(End::WriterLost)`: no writer.
    fn hand(&self, mut item: Item, deadline: Instant) -> Result<(), End> {
        loop {
            match self.sender.try_send(item) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(back)) if Instant::now() < deadline => {
                    item = back;
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(TrySendError::Full(_)) => return Err(End::TimedOut),
                Err(TrySendError::Disconnected(_)) => return Err(End::WriterLost),
            }
        }
    }

    /// Asks the writer to write out what it has, waiting `wait` at most. `Some(true)`: written;
    /// `Some(false)`: the flush failed; `None`: no answer in time (or no writer).
    pub fn flush(&self, wait: Duration) -> Option<bool> {
        let deadline = Instant::now() + wait;
        let (done, answer) = mpsc::channel();
        if self.hand(Item::Flush(done), deadline).is_err() {
            return None;
        }
        answer
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
    }

    /// Ends the session (see the module notes), waiting `wait` at most in all.
    pub fn close(&self, wait: Duration) -> End {
        let deadline = Instant::now() + wait;
        self.accepting.store(false, Ordering::SeqCst);
        let settle = Instant::now() + INFLIGHT_WAIT.min(wait);
        while self.counters.in_flight.load(Ordering::SeqCst) != 0 {
            if Instant::now() >= settle {
                self.counters.inflight_timeout.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::yield_now();
        }
        let (done, answer) = mpsc::channel();
        if let Err(end) = self.hand(Item::Close(done), deadline) {
            return end;
        }
        match answer.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(true) => End::Complete,
            Ok(false) => End::WriteFailed,
            Err(RecvTimeoutError::Timeout) => End::TimedOut,
            Err(RecvTimeoutError::Disconnected) => End::WriterLost,
        }
    }
}

/// The writer's file; after a failed write or flush it writes nothing more.
///
/// Not buffered in the process: each line is handed to the system in one write, and counted as
/// written only when that write succeeded (a line kept in a buffer of ours and lost at a failed
/// flush would have been counted written though it never was). A line is in the file once the
/// tray ends, however it ends; a power loss may still lose what the system had not stored.
struct Out {
    writer: Option<Box<dyn Write + Send>>,
    size: u64,
}

impl Out {
    fn line(&mut self, line: &str) -> bool {
        let Some(writer) = self.writer.as_mut() else {
            return false;
        };
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        if writer.write_all(&bytes).is_err() {
            self.writer = None;
            return false;
        }
        self.size += line.len() as u64 + 1;
        true
    }

    fn flush(&mut self) -> bool {
        let Some(writer) = self.writer.as_mut() else {
            return false;
        };
        if writer.flush().is_err() {
            self.writer = None;
            return false;
        }
        true
    }
}

fn run_writer(out: Box<dyn Write + Send>, receiver: Receiver<Item>, cap: u64, c: &Counters) {
    // A panic here ends the writer: the sink then counts its events as `write_failed`, and the
    // end is `WriterLost` (the file has no end record). Nothing of it reaches the tray.
    let _ = catch_unwind(AssertUnwindSafe(|| write_items(out, &receiver, cap, c)));
}

fn write_items(out: Box<dyn Write + Send>, receiver: &Receiver<Item>, cap: u64, c: &Counters) {
    let mut out = Out {
        writer: Some(out),
        size: 0,
    };
    let mut capped = false;
    loop {
        let item = match receiver.try_recv() {
            Ok(item) => item,
            Err(mpsc::TryRecvError::Empty) => {
                // Idle: what is buffered goes out now.
                if out.writer.is_some() && !out.flush() {
                    c.flush_failed.fetch_add(1, Ordering::Relaxed);
                }
                match receiver.recv() {
                    Ok(item) => item,
                    Err(_) => return, // no end asked for: the file has no end record
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
        };
        match item {
            Item::Event(event) => {
                if capped {
                    c.over_cap.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let line = event.json();
                if out.size + line.len() as u64 + 1 + END_ROOM > cap {
                    capped = true;
                    c.over_cap.fetch_add(1, Ordering::Relaxed);
                    out.line(&record_json(
                        "log_cap_reached",
                        &[
                            ("cap_bytes", V::U(cap)),
                            ("first_lost_seq", V::U(event.seq)),
                        ],
                    ));
                    continue;
                }
                if out.line(&line) {
                    c.written.fetch_add(1, Ordering::Relaxed);
                } else {
                    c.write_failed.fetch_add(1, Ordering::Relaxed);
                }
            }
            Item::Flush(done) => {
                let ok = out.flush();
                if !ok {
                    c.flush_failed.fetch_add(1, Ordering::Relaxed);
                }
                let _ = done.send(ok);
            }
            Item::Close(done) => {
                let n = |a: &AtomicU64| a.load(Ordering::SeqCst);
                let issued = n(&c.issued);
                let written = n(&c.written);
                let lost = n(&c.queue_full) + n(&c.over_cap) + n(&c.write_failed);
                let flush_failed = n(&c.flush_failed);
                let inflight_timeout = c.inflight_timeout.load(Ordering::SeqCst);
                let stopped = c.stopped.load(Ordering::SeqCst);
                let end = record_json(
                    "session_end",
                    &[
                        ("session", V::U(c.session.load(Ordering::SeqCst))),
                        ("issued", V::U(issued)),
                        ("written", V::U(written)),
                        ("queue_full", V::U(n(&c.queue_full))),
                        ("over_cap", V::U(n(&c.over_cap))),
                        ("write_failed", V::U(n(&c.write_failed))),
                        ("flush_failed", V::U(flush_failed)),
                        ("after_close", V::U(n(&c.after_close))),
                        ("inflight_timeout", V::B(inflight_timeout)),
                        ("capped", V::B(capped)),
                        ("stopped", V::B(stopped)),
                        ("stop_reason", V::W(c.stop_word())),
                        (
                            "lossless",
                            V::B(
                                written == issued
                                    && lost == 0
                                    && flush_failed == 0
                                    && !inflight_timeout
                                    && !stopped
                                    && !capped,
                            ),
                        ),
                    ],
                );
                // The end is reported as written only when it was, and flushed.
                let ok = out.line(&end) && out.flush();
                let _ = done.send(ok);
                return;
            }
        }
    }
}

#[cfg(windows)]
fn thread_id() -> u32 {
    // SAFETY: no arguments; the calling thread's id.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn thread_id() -> u32 {
    0
}

// --- Reading a session back: the evidence it is (R2-03) -------------------------------------

mod audit;
pub use audit::{audit, coverage, Audit, Coverage};

// --- The process's one sink -------------------------------------------------------------------

static ENABLED: AtomicBool = AtomicBool::new(false);
static SINK: OnceLock<Sink> = OnceLock::new();
/// The session's result file (R2-02), next to its log.
static RESULT: OnceLock<PathBuf> = OnceLock::new();
/// How long the quit waits for the result file to be written, after the end's wait.
pub const RESULT_WAIT: Duration = Duration::from_millis(200);

thread_local! {
    /// The settings dialog's generation while it is observed (UI thread; 0 otherwise).
    static GEN: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// A test's own sink, for its thread only.
    static TEST_SINK: std::cell::RefCell<Option<Arc<Sink>>> = const { std::cell::RefCell::new(None) };
}

/// Whether events are recorded in this run: one relaxed atomic load (plus, in test builds only, a
/// look at the thread's test sink).
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed) || test_enabled()
}

#[cfg(test)]
fn test_enabled() -> bool {
    TEST_SINK.with(|sink| sink.borrow().is_some())
}

#[cfg(not(test))]
#[inline(always)]
fn test_enabled() -> bool {
    false
}

/// Turns the diagnostics on for this run, writing to a new file in `<app_dir>\logs`
/// (`ui-events-<unix seconds>-<pid>.jsonl`). Called once, before the UI starts.
pub fn start(app_dir: &Path) -> Result<PathBuf, StartError> {
    let dir = app_dir.join("logs");
    match std::fs::symlink_metadata(&dir) {
        // A junction or a symbolic link is not followed (written through only as a real folder).
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(StartError::Reparse),
        Ok(metadata) if !metadata.is_dir() => return Err(StartError::Folder),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir(&dir).map_err(|_| StartError::Folder)?;
        }
        Err(_) => return Err(StartError::Folder),
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!("ui-events-{seconds}-{}.jsonl", std::process::id()));
    start_at(&path)?;
    Ok(path)
}

/// `start` with the file named.
pub fn start_at(path: &Path) -> Result<(), StartError> {
    if SINK.get().is_some() {
        return Err(StartError::AlreadyStarted);
    }
    let result = result_path(path);
    if result.exists() {
        return Err(StartError::File);
    }
    let sink = Sink::open(path, QUEUE_CAP, FILE_CAP)?;
    SINK.set(sink).map_err(|_| StartError::AlreadyStarted)?;
    let _ = RESULT.set(result);
    ENABLED.store(true, Ordering::SeqCst);
    if let Some(sink) = SINK.get() {
        sink.begin();
    }
    Ok(())
}

/// The result file of the log at `log`: `<name>.result.json` beside it.
pub fn result_path(log: &Path) -> PathBuf {
    log.with_extension("result.json")
}

/// Tells the person that the diagnostics they asked for did not start: a message box on a thread
/// of its own (the tray never waits for it).
pub fn tell_start_failed(error: StartError) {
    #[cfg(windows)]
    {
        use crate::i18n::{fill, t, Key, Lang};
        let lang = Lang::detect();
        let text = fill(
            lang,
            Key::DiagnosticStartFailed,
            &[("reason", error.word())],
        );
        let title = t(lang, Key::Title);
        let _ = std::thread::Builder::new()
            .name("ui-diagnostics-notice".into())
            .spawn(move || {
                let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
                let (text, title) = (wide(&text), wide(&title));
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    MessageBoxW, MB_ICONWARNING, MB_OK,
                };
                // SAFETY: NUL-terminated buffers that live for the call; no owner window.
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        text.as_ptr(),
                        title.as_ptr(),
                        MB_OK | MB_ICONWARNING,
                    )
                };
            });
    }
    #[cfg(not(windows))]
    let _ = error;
}

/// Records one event (nothing when off). Call sites use `diag_event!`, which evaluates nothing
/// when off.
pub fn emit(kind: &'static str, fields: &[(&'static str, V)]) {
    #[cfg(test)]
    {
        let sink = TEST_SINK.with(|sink| sink.borrow().clone());
        if let Some(sink) = sink {
            sink.emit(kind, fields);
            return;
        }
    }
    if ENABLED.load(Ordering::Relaxed) {
        if let Some(sink) = SINK.get() {
            sink.emit(kind, fields);
        }
    }
}

/// How a session ended, as the process saw it (R2-02): the end's I/O result, whether every
/// hand-over under way was waited for, whether the diagnostics had stopped, and whether this was
/// recorded in the session's result file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub end: End,
    pub drained: bool,
    pub stopped: bool,
    pub recorded: bool,
}

/// The session's end (see the module notes). `None` when the diagnostics never started.
pub fn finish(wait: Duration) -> Option<Outcome> {
    SINK.get()
        .map(|sink| close_and_record(sink, RESULT.get().map(PathBuf::as_path), wait, RESULT_WAIT))
}

/// Ends `sink`'s session (`wait` at most) and then writes its result file at `result` (made new,
/// on a thread of its own, `result_wait` at most): the session's identifier and the end as this
/// process saw it, decided here and never by the writer. A writer that writes its end record
/// after the wait ran out cannot change it: the result says `timed_out`. Without a result file
/// (not written, not in time, not readable) a log is never complete evidence.
pub fn close_and_record(
    sink: &Sink,
    result: Option<&Path>,
    wait: Duration,
    result_wait: Duration,
) -> Outcome {
    let end = sink.close(wait);
    let c = sink.counters();
    let drained = !c.inflight_timeout.load(Ordering::SeqCst);
    let stopped = c.stopped.load(Ordering::SeqCst);
    let line = record_json(
        "session_result",
        &[
            ("format", V::U(FORMAT)),
            ("session", V::U(sink.session())),
            ("end", V::W(end.word())),
            ("drained", V::B(drained)),
            ("stopped", V::B(stopped)),
            ("stop_reason", V::W(c.stop_word())),
        ],
    );
    let recorded = result.is_some_and(|path| write_result(path.to_path_buf(), line, result_wait));
    Outcome {
        end,
        drained,
        stopped,
        recorded,
    }
}

/// Writes `line` to a new file at `path` on a thread of its own, waiting `wait` at most.
fn write_result(path: PathBuf, line: String, wait: Duration) -> bool {
    let (done, answer) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("ui-diagnostics-result".into())
        .spawn(move || {
            let written = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|mut file| {
                    file.write_all(line.as_bytes())?;
                    file.write_all(b"\n")?;
                    file.flush()
                })
                .is_ok();
            let _ = done.send(written);
        });
    spawned.is_ok() && answer.recv_timeout(wait).unwrap_or(false)
}

/// The sink events go to now (the thread's test sink in tests, else the run's).
fn with_current_sink(work: impl FnOnce(&Sink)) {
    #[cfg(test)]
    {
        let sink = TEST_SINK.with(|sink| sink.borrow().clone());
        if let Some(sink) = sink {
            work(&sink);
            return;
        }
    }
    if let Some(sink) = SINK.get() {
        work(sink);
    }
}

/// A panic of the diagnostics (R2-01): the session is marked stopped with its reason (in the end
/// record and the result file, even when no event can be written any more), they say so if they
/// still can, and they are off for the rest of the run.
fn disable_after_panic(reason: &'static str) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        with_current_sink(|sink| {
            sink.counters().stop(reason);
            sink.emit("diag_disabled", &[("reason", V::W(reason))]);
        });
    }));
    ENABLED.store(false, Ordering::SeqCst);
    #[cfg(test)]
    TEST_SINK.with(|sink| sink.borrow_mut().take());
}

/// Runs recording code; a panic in it turns the diagnostics off instead of leaving the call.
pub fn guarded(record: impl FnOnce()) {
    guarded_as("panic_recording", record);
}

/// `guarded`, the stop recorded as `reason`.
pub fn guarded_as(reason: &'static str, record: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(record)).is_err() {
        disable_after_panic(reason);
    }
}

/// Records an event when on; when off, evaluates none of its arguments.
#[macro_export]
macro_rules! diag_event {
    ($kind:expr $(, $name:expr => $value:expr)* $(,)?) => {
        if $crate::diag::enabled() {
            $crate::diag::emit($kind, &[$(($name, $value)),*]);
        }
    };
}

/// A timed piece of work when on (`Some(Span)`); when off, `None` and nothing evaluated.
#[macro_export]
macro_rules! diag_span {
    ($begin:expr, $end:expr $(, $name:expr => $value:expr)* $(,)?) => {
        if $crate::diag::enabled() {
            Some($crate::diag::Span::new($begin, $end, &[$(($name, $value)),*]))
        } else {
            None
        }
    };
}

/// A timed piece of work: `<begin>` now, `<end>` with its duration (`dur_us`) when dropped.
pub struct Span {
    end: &'static str,
    started: Instant,
    fields: Vec<(&'static str, V)>,
}

impl Span {
    pub fn new(begin: &'static str, end: &'static str, fields: &[(&'static str, V)]) -> Span {
        emit(begin, fields);
        Span {
            end,
            started: Instant::now(),
            fields: fields.to_vec(),
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.fields
            .push(("dur_us", V::U(self.started.elapsed().as_micros() as u64)));
        emit(self.end, &self.fields);
    }
}

// --- The operations queue and what caused a request --------------------------------------------

static OP_ENQUEUED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The input whose Access page decision asked for an administration request not yet taken
    /// by the UI (0: a request asked for outside any tracked input).
    static PENDING_ASK: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    /// The input that caused the operation the UI is handing over now (`SendCause`).
    static SEND_CAUSE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The Access page posted an administration request during input `input`.
///
/// R2-04: kept with the dialog generation it was asked in, in one place, as the dialog keeps its
/// request (`ADMIN_ASK`): a later ask replaces it.
pub fn note_ask(input: u64) {
    let generation = GEN.with(Cell::get);
    PENDING_ASK.with(|ask| ask.set(Some((generation, input))));
}

/// The UI takes the dialog's request: the input that asked for it, if one did.
///
/// R2-04: called only once the dialog's request of `generation` was taken (`take_admin`); the
/// input of an ask of another generation is left for its own request.
pub fn take_ask_input(generation: u64) -> Option<u64> {
    PENDING_ASK.with(|ask| match ask.get() {
        Some((asked, input)) if asked == generation => {
            ask.set(None);
            Some(input)
        }
        _ => None,
    })
}

/// While it lives, operations handed over are recorded as caused by `cause`.
pub struct SendCause(Option<u64>);

impl SendCause {
    pub fn set(cause: Option<u64>) -> SendCause {
        SendCause(SEND_CAUSE.with(|now| now.replace(cause)))
    }
}

impl Drop for SendCause {
    fn drop(&mut self) {
        SEND_CAUSE.with(|now| now.set(self.0));
    }
}

/// The UI hands an operation to the queue: its number in the queue's order (`op_seq`: the n-th
/// operation handed over; the operations thread counts the same way), its kind, its correlation id
/// (an admin request's or a save's id; 0 if none) and the input that caused it (`cause_input`, -1
/// when none is known). Call only when `enabled()`.
pub fn op_enqueue(kind: &'static str, corr: u64) -> u64 {
    let op_seq = OP_ENQUEUED.fetch_add(1, Ordering::SeqCst) + 1;
    let cause = SEND_CAUSE.with(Cell::get).map_or(-1, |input| input as i64);
    emit(
        "op_enqueue",
        &[
            ("op_seq", V::U(op_seq)),
            ("op", V::W(kind)),
            ("corr", V::U(corr)),
            ("cause_input", V::I(cause)),
        ],
    );
    op_seq
}

// --- The watch timer ----------------------------------------------------------------------------

#[derive(Default)]
struct Ticks {
    count: u64,
    total_us: u64,
    max_us: u64,
    slow: u64,
}

static TICKS: Mutex<Ticks> = Mutex::new(Ticks {
    count: 0,
    total_us: 0,
    max_us: 0,
    slow: 0,
});

/// One watch timer tick took `dur_us`: written on its own when slow, summed up every
/// `TICK_SUMMARY_EVERY` ticks. Call only when `enabled()`.
pub fn watch_tick(dur_us: u64) {
    if dur_us >= SLOW_TICK_US {
        emit("watch_tick_slow", &[("dur_us", V::U(dur_us))]);
    }
    let summary = {
        let mut ticks = TICKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ticks.count += 1;
        ticks.total_us += dur_us;
        ticks.max_us = ticks.max_us.max(dur_us);
        if dur_us >= SLOW_TICK_US {
            ticks.slow += 1;
        }
        (ticks.count >= TICK_SUMMARY_EVERY).then(|| std::mem::take(&mut *ticks))
    };
    if let Some(t) = summary {
        emit(
            "watch_ticks",
            &[
                ("count", V::U(t.count)),
                ("total_us", V::U(t.total_us)),
                ("max_us", V::U(t.max_us)),
                ("slow", V::U(t.slow)),
            ],
        );
    }
}

/// Where an input was put in relation to one target button: `on_target` (inside it and given to
/// it), `missed_target` (inside it, given to another window), `captured_outside` (given to it from
/// outside: its mouse capture), `elsewhere` (neither).
pub fn target_verdict(inside: bool, receiver_is_target: bool) -> &'static str {
    match (inside, receiver_is_target) {
        (true, true) => "on_target",
        (true, false) => "missed_target",
        (false, true) => "captured_outside",
        (false, false) => "elsewhere",
    }
}

// --- Win32: the dialog's windows and its input --------------------------------------------------

#[cfg(windows)]
pub(crate) use win::{admin_decision, command_reached, control_state, input_begin, watch_window};

#[cfg(windows)]
mod win {
    use super::{emit, enabled, guarded, note_ask, target_verdict, GEN, V};
    use std::cell::Cell;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{MapWindowPoints, ScreenToClient};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetFocus, IsWindowEnabled};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, GetClassNameW, GetDlgCtrlID, GetParent, GetWindow, GetWindowRect,
        IsChild, IsWindowVisible, WindowFromPoint, GW_HWNDPREV, MSG, WINDOWPOS, WM_CAPTURECHANGED,
        WM_ENABLE, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCDESTROY,
        WM_NCHITTEST, WM_SETFOCUS, WM_SYSCHAR, WM_WINDOWPOSCHANGED,
    };

    const BM_CLICK: u32 = 0x00F5;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const SWP_HIDEWINDOW: u32 = 0x0080;
    /// The id of the diagnostics' subclass (distinct from the dialog's own tab subclass).
    const DIAG_SUBCLASS_ID: usize = 0xD1A6;
    /// The confirmation's buttons (`実行する` / `確認を戻る`, ids::page(1, 1, 0) and (1, 1, 1)).
    pub const TARGETS: [i32; 2] = [1105, 1106];
    const P_CTRL: [&str; 4] = ["p1_ctrl", "p2_ctrl", "p3_ctrl", "p4_ctrl"];
    const P_ENABLED: [&str; 4] = ["p1_enabled", "p2_enabled", "p3_enabled", "p4_enabled"];
    const P_VISIBLE: [&str; 4] = ["p1_visible", "p2_visible", "p3_visible", "p4_visible"];

    /// The input being handled on this thread (all of it `Copy`: read and replaced, never
    /// borrowed across a call, so a message handled inside another sees a consistent state).
    #[derive(Clone, Copy)]
    struct Ctx {
        id: u64,
        kind: &'static str,
        delivered: u32,
        first_ctrl: i64,
        commands: u32,
        command_ctrl: i64,
        command_code: u64,
        decision: &'static str,
        ask_posted: bool,
        dialog_took: bool,
        started: Option<Instant>,
    }

    const NO_INPUT: Ctx = Ctx {
        id: 0,
        kind: "none",
        delivered: 0,
        first_ctrl: -1,
        commands: 0,
        command_ctrl: -1,
        command_code: 0,
        decision: "none",
        ask_posted: false,
        dialog_took: false,
        started: None,
    };

    thread_local! {
        static INPUT: Cell<Ctx> = const { Cell::new(NO_INPUT) };
        static NEXT_INPUT: Cell<u64> = const { Cell::new(0) };
        /// The diagnostics' own Win32 calls are under way: what they cause is not input.
        static IN_PROBE: Cell<bool> = const { Cell::new(false) };
        /// The last hit test written (dialog generation, window, result): only a change is.
        static LAST_HIT: Cell<(u64, usize, isize)> = const { Cell::new((0, 0, 0)) };
        /// The observed dialog (its window), 0 when none.
        static WATCHED: Cell<usize> = const { Cell::new(0) };
    }

    fn update(change: impl FnOnce(&mut Ctx)) {
        INPUT.with(|cell| {
            let mut ctx = cell.get();
            change(&mut ctx);
            cell.set(ctx);
        });
    }

    /// The input being handled now (0: none tracked).
    pub fn current_input() -> u64 {
        INPUT.with(Cell::get).id
    }

    /// Runs the diagnostics' own Win32 calls; messages they cause are not recorded as input.
    pub(super) fn probing<R>(calls: impl FnOnce() -> R) -> R {
        let before = IN_PROBE.with(|p| p.replace(true));
        let result = calls();
        IN_PROBE.with(|p| p.set(before));
        result
    }

    /// A control's class as a fixed word (never the window's text; nothing allocated).
    fn class_word(hwnd: HWND) -> &'static str {
        let mut buf = [0u16; 32];
        // SAFETY: a buffer of ours with its length.
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        let name = &buf[..n.max(0) as usize];
        let is = |word: &str| word.encode_utf16().eq(name.iter().copied());
        for (class, word) in [
            ("Button", "button"),
            ("Edit", "edit"),
            ("Static", "static"),
            ("SysListView32", "listview"),
            ("SysTabControl32", "tab"),
            ("SysHeader32", "header"),
            ("#32770", "dialog"),
            ("ComboBox", "combobox"),
        ] {
            if is(class) {
                return word;
            }
        }
        "other"
    }

    fn watched() -> HWND {
        WATCHED.with(Cell::get) as HWND
    }

    /// A window's id as far as the observed dialog is concerned: -1 none, 0 the dialog itself, its
    /// control id for one of its own descendants, -2 any other window (never identified further).
    fn own_id(hwnd: HWND) -> i64 {
        let dialog = watched();
        if hwnd.is_null() {
            return -1;
        }
        if dialog.is_null() {
            return -2;
        }
        if hwnd == dialog {
            return 0;
        }
        // SAFETY: a relation query between window handles.
        if unsafe { IsChild(dialog, hwnd) } != 0 {
            // SAFETY: one of our own windows.
            i64::from(unsafe { GetDlgCtrlID(hwnd) })
        } else {
            -2
        }
    }

    /// Starts observing the dialog of `generation` (`window`) and every child window it has now.
    /// Diagnostic state of an earlier dialog (whose window may even have the same handle) is
    /// dropped first.
    pub(crate) fn watch_window(window: HWND, generation: u64) {
        if !enabled() || window.is_null() {
            return;
        }
        guarded(|| {
            WATCHED.with(|w| w.set(window as usize));
            GEN.with(|g| g.set(generation));
            LAST_HIT.with(|h| h.set((0, 0, 0)));
            let mut counts = (0u64, 0u64);
            attach(window, &mut counts);
            unsafe extern "system" fn each(child: HWND, counts: LPARAM) -> i32 {
                // R2-05: nothing of the diagnostics unwinds into Windows' enumeration. A panic
                // stops them (the session is marked stopped) and the enumeration: the windows
                // subclassed so far keep a subclass that records nothing from then on and is
                // removed with its window (`observe`, WM_NCDESTROY).
                enum_step("panic_enum_callback", || {
                    #[cfg(test)]
                    if super::tests::PANIC_IN_ENUM.with(|p| p.replace(false)) {
                        panic!("injected enumeration panic");
                    }
                    // SAFETY: the counts of the call below, alive while it enumerates.
                    let counts = unsafe { &mut *(counts as *mut (u64, u64)) };
                    attach(child, counts);
                    true
                })
            }
            // SAFETY: enumerates our own window's children on its thread; the counts outlive it.
            unsafe { EnumChildWindows(window, Some(each), &mut counts as *mut _ as LPARAM) };
            // After a stop this goes nowhere: the end record and the result say `stopped`.
            emit(
                "watch_summary",
                &[("attached", V::U(counts.0)), ("failed", V::U(counts.1))],
            );
        });
    }

    /// One step of an enumeration callback (R2-05): `work` says whether to go on; a panic in it
    /// never reaches the `extern "system"` boundary: it stops the diagnostics and the enumeration.
    fn enum_step(reason: &'static str, work: impl FnOnce() -> bool) -> i32 {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
            Ok(true) => 1,
            Ok(false) => 0,
            Err(_) => {
                super::disable_after_panic(reason);
                0
            }
        }
    }

    fn attach(hwnd: HWND, counts: &mut (u64, u64)) {
        // SAFETY: our own window on its thread; the procedure removes itself at WM_NCDESTROY.
        // Subclassing a window twice with the same id and procedure replaces, never stacks.
        let ok = unsafe { SetWindowSubclass(hwnd, Some(observe), DIAG_SUBCLASS_ID, 0) } != 0;
        if ok {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
        // SAFETY: any window handle.
        let parent = unsafe { GetParent(hwnd) };
        emit(
            "control_watch",
            &[
                ("ctrl", V::I(own_id(hwnd))),
                ("class", V::W(class_word(hwnd))),
                ("parent", V::I(own_id(parent))),
                ("ok", V::B(ok)),
            ],
        );
    }

    /// The rectangle of `hwnd` in the observed dialog's client coordinates.
    fn rect_in_dialog(hwnd: HWND) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: queries of our own windows with a rectangle of ours.
        unsafe {
            GetWindowRect(hwnd, &mut rect);
            MapWindowPoints(
                std::ptr::null_mut(),
                watched(),
                &mut rect as *mut RECT as *mut POINT,
                2,
            );
        }
        rect
    }

    /// One control's state now: visible, enabled, focus, rectangle in the dialog's client
    /// coordinates, z-order position among its siblings (0: top), parent and DPI.
    pub(crate) fn control_state(reason: &'static str, hwnd: HWND) {
        if !enabled() || hwnd.is_null() {
            return;
        }
        guarded(|| {
            let rect = rect_in_dialog(hwnd);
            let mut z = 0i64;
            // SAFETY: queries of our own windows.
            let (visible, enabled_now, focus, parent) = unsafe {
                let mut prev = GetWindow(hwnd, GW_HWNDPREV);
                while !prev.is_null() && z < 10_000 {
                    z += 1;
                    prev = GetWindow(prev, GW_HWNDPREV);
                }
                (
                    IsWindowVisible(hwnd) != 0,
                    IsWindowEnabled(hwnd) != 0,
                    GetFocus() == hwnd,
                    GetParent(hwnd),
                )
            };
            let dpi = crate::dialog::api::dpi_for_window(hwnd).unwrap_or(0);
            emit(
                "control_state",
                &[
                    ("reason", V::W(reason)),
                    ("input", V::U(current_input())),
                    ("ctrl", V::I(own_id(hwnd))),
                    ("class", V::W(class_word(hwnd))),
                    ("visible", V::B(visible)),
                    ("enabled", V::B(enabled_now)),
                    ("focus", V::B(focus)),
                    ("x", V::I(i64::from(rect.left))),
                    ("y", V::I(i64::from(rect.top))),
                    ("w", V::I(i64::from(rect.right - rect.left))),
                    ("h", V::I(i64::from(rect.bottom - rect.top))),
                    ("z", V::I(z)),
                    ("parent", V::I(own_id(parent))),
                    ("dpi", V::U(u64::from(dpi))),
                ],
            );
        });
    }

    /// A descendant of the observed dialog by control id (null if none).
    fn find(id: i32) -> HWND {
        struct Search {
            id: i32,
            found: HWND,
        }
        unsafe extern "system" fn each(child: HWND, search: LPARAM) -> i32 {
            enum_step("panic_enum_callback", || {
                // SAFETY: the search of the call below, alive while it enumerates.
                let search = unsafe { &mut *(search as *mut Search) };
                // SAFETY: any window handle.
                if unsafe { GetDlgCtrlID(child) } == search.id {
                    search.found = child;
                    return false;
                }
                true
            })
        }
        let mut search = Search {
            id,
            found: std::ptr::null_mut(),
        };
        // SAFETY: enumerates our own dialog's descendants; the search outlives the call.
        unsafe { EnumChildWindows(watched(), Some(each), &mut search as *mut _ as LPARAM) };
        search.found
    }

    /// The UI's message loop takes `msg` while the dialog (`dialog`) is shown: when it is a left
    /// mouse button message, a mnemonic key (`WM_SYSCHAR`) or a `BM_CLICK` for the dialog or one of
    /// its controls, it is one input until the returned scope is dropped (after the message was
    /// handled). Anything else, or a message for a window outside the dialog: `None`.
    pub(crate) fn input_begin(dialog: HWND, msg: &MSG) -> Option<InputScope> {
        if !enabled() || dialog.is_null() || dialog != watched() {
            return None;
        }
        let (kind, message) = match msg.message {
            WM_LBUTTONDOWN => ("mouse", "lbutton_down"),
            WM_LBUTTONUP => ("mouse", "lbutton_up"),
            WM_LBUTTONDBLCLK => ("mouse", "lbutton_dblclk"),
            WM_SYSCHAR => ("mnemonic", "syschar"),
            BM_CLICK => ("bm_click_queued", "bm_click"),
            _ => return None,
        };
        // SAFETY: a relation query between window handles.
        if msg.hwnd != dialog && unsafe { IsChild(dialog, msg.hwnd) } == 0 {
            return None; // delivered outside the dialog: not observed
        }
        let id = NEXT_INPUT.with(|n| {
            n.set(n.get() + 1);
            n.get()
        });
        let previous = INPUT.with(|cell| {
            cell.replace(Ctx {
                id,
                kind,
                started: Some(Instant::now()),
                ..NO_INPUT
            })
        });
        guarded(|| record_input(id, kind, message, msg));
        Some(InputScope { previous, id })
    }

    fn record_input(id: u64, kind: &'static str, message: &'static str, msg: &MSG) {
        let receiver = msg.hwnd;
        let pointer = kind == "mouse";
        // The message's point (client coordinates of the receiver) and its time's cursor position
        // (`MSG.pt`), both in the dialog's client coordinates.
        let mut at = POINT {
            x: (msg.lParam & 0xFFFF) as u16 as i16 as i32,
            y: ((msg.lParam >> 16) & 0xFFFF) as u16 as i16 as i32,
        };
        let mut cursor = msg.pt;
        let (capture, focus, hit) = probing(|| {
            // SAFETY: queries of our own windows with points of ours; `WindowFromPoint` may send
            // WM_NCHITTEST to our windows (marked as the probe's).
            unsafe {
                MapWindowPoints(receiver, watched(), &mut at, 1);
                ScreenToClient(watched(), &mut cursor);
                (GetCapture(), GetFocus(), WindowFromPoint(msg.pt))
            }
        });
        let mut fields = vec![
            ("input", V::U(id)),
            ("route", V::W(kind)),
            ("msg", V::W(message)),
            ("receiver_ctrl", V::I(own_id(receiver))),
            ("receiver_class", V::W(class_word(receiver))),
            ("capture_ctrl", V::I(own_id(capture))),
            ("focus_ctrl", V::I(own_id(focus))),
        ];
        if pointer {
            fields.extend([
                ("x", V::I(i64::from(at.x))),
                ("y", V::I(i64::from(at.y))),
                ("cursor_x", V::I(i64::from(cursor.x))),
                ("cursor_y", V::I(i64::from(cursor.y))),
                (
                    "cursor_agrees",
                    V::B((at.x - cursor.x).abs() <= 1 && (at.y - cursor.y).abs() <= 1),
                ),
                ("hit_ctrl", V::I(own_id(hit))),
                ("hit_is_receiver", V::B(hit == receiver)),
            ]);
        }
        emit("input_received", &fields);
        for target_id in TARGETS {
            let target = find(target_id);
            let mut fields = vec![
                ("input", V::U(id)),
                ("target", V::I(i64::from(target_id))),
                ("found", V::B(!target.is_null())),
            ];
            if !target.is_null() {
                let rect = rect_in_dialog(target);
                // SAFETY: queries of our own window.
                let (visible, enabled_now) =
                    unsafe { (IsWindowVisible(target) != 0, IsWindowEnabled(target) != 0) };
                fields.extend([
                    ("x", V::I(i64::from(rect.left))),
                    ("y", V::I(i64::from(rect.top))),
                    ("w", V::I(i64::from(rect.right - rect.left))),
                    ("h", V::I(i64::from(rect.bottom - rect.top))),
                    ("visible", V::B(visible)),
                    ("enabled", V::B(enabled_now)),
                ]);
                // Its parents up to the dialog: each one's id, enabled and visible state.
                let mut chain_enabled = true;
                let mut depth = 0usize;
                // SAFETY: walking up our own window's parents.
                let mut parent = unsafe { GetParent(target) };
                while !parent.is_null() && depth < P_CTRL.len() {
                    // SAFETY: queries of our own window.
                    let (on, shown) =
                        unsafe { (IsWindowEnabled(parent) != 0, IsWindowVisible(parent) != 0) };
                    chain_enabled &= on;
                    fields.extend([
                        (P_CTRL[depth], V::I(own_id(parent))),
                        (P_ENABLED[depth], V::B(on)),
                        (P_VISIBLE[depth], V::B(shown)),
                    ]);
                    depth += 1;
                    if parent == watched() {
                        break;
                    }
                    // SAFETY: as above.
                    parent = unsafe { GetParent(parent) };
                }
                fields.extend([
                    ("depth", V::U(depth as u64)),
                    ("chain_enabled", V::B(chain_enabled)),
                    ("receiver_is_target", V::B(receiver == target)),
                ]);
                if pointer {
                    let inside = at.x >= rect.left
                        && at.x < rect.right
                        && at.y >= rect.top
                        && at.y < rect.bottom;
                    fields.extend([
                        ("inside", V::B(inside)),
                        ("verdict", V::W(target_verdict(inside, receiver == target))),
                    ]);
                }
            }
            emit("input_target", &fields);
        }
    }

    /// One input, from the loop's taking of its message to the end of its handling.
    pub(crate) struct InputScope {
        previous: Ctx,
        id: u64,
    }

    impl InputScope {
        /// The dialog's own message handling (`IsDialogMessageW`) took the message.
        pub fn dialog_took(&self) {
            update(|ctx| ctx.dialog_took = true);
        }
    }

    impl Drop for InputScope {
        fn drop(&mut self) {
            let ctx = INPUT.with(|cell| cell.replace(self.previous));
            if !enabled() || ctx.id != self.id {
                return;
            }
            guarded(|| {
                emit(
                    "input_done",
                    &[
                        ("input", V::U(ctx.id)),
                        ("route", V::W(ctx.kind)),
                        ("dialog_took", V::B(ctx.dialog_took)),
                        ("delivered", V::U(u64::from(ctx.delivered))),
                        ("first_delivered_ctrl", V::I(ctx.first_ctrl)),
                        ("command_reached", V::B(ctx.commands > 0)),
                        ("commands", V::U(u64::from(ctx.commands))),
                        ("command_ctrl", V::I(ctx.command_ctrl)),
                        ("command_code", V::U(ctx.command_code)),
                        ("decision", V::W(ctx.decision)),
                        ("ask_posted", V::B(ctx.ask_posted)),
                        (
                            "dur_us",
                            V::U(ctx.started.map_or(0, |s| s.elapsed().as_micros() as u64)),
                        ),
                    ],
                );
            });
        }
    }

    /// The dialog's procedure got `WM_COMMAND` (`id`, `code`): recorded with the input it came
    /// of. Returns that input (0: none tracked: a direct send, a key other than a mnemonic, a timer).
    pub fn command_reached(id: i32, code: u64) -> u64 {
        let mut input = 0;
        update(|ctx| {
            input = ctx.id;
            if ctx.id != 0 {
                if ctx.commands == 0 {
                    ctx.command_ctrl = i64::from(id);
                    ctx.command_code = code;
                }
                ctx.commands += 1;
            }
        });
        input
    }

    /// What the Access page decided for a button (`button`: None when it did nothing before a
    /// button was told apart), with the input it came of. A request asked for is noted for the UI.
    pub fn admin_decision(button: Option<usize>, result: &'static str, reason: &'static str) {
        if !enabled() {
            return;
        }
        let asked = result.ends_with("ask_posted");
        let mut input = 0;
        update(|ctx| {
            input = ctx.id;
            ctx.decision = result;
            ctx.ask_posted |= asked;
        });
        if asked {
            note_ask(input);
        }
        emit(
            "admin_button_decision",
            &[
                ("input", V::U(input)),
                ("button", V::I(button.map_or(-1, |b| b as i64))),
                ("result", V::W(result)),
                ("reason", V::W(reason)),
            ],
        );
    }

    /// The observing subclass: records, then returns exactly what the next procedure returns.
    /// Recording is skipped for the probe's own calls and turned off by a panic; the message is
    /// handed on in every case.
    unsafe extern "system" fn observe(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> isize {
        if msg == WM_NCDESTROY {
            if enabled() {
                guarded(|| destroyed(hwnd));
            }
            // SAFETY: our own subclass of this window, still alive during WM_NCDESTROY.
            unsafe { RemoveWindowSubclass(hwnd, Some(observe), DIAG_SUBCLASS_ID) };
            // SAFETY: the next handler of the chain, with the message as it came.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        let record = enabled() && !IN_PROBE.with(Cell::get);
        if record {
            guarded(|| before(hwnd, msg, wparam, lparam));
        }
        // SAFETY: the next handler of the chain, with the message as it came.
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        if record && msg == WM_NCHITTEST {
            guarded(|| hit_test(hwnd, result));
        }
        result
    }

    fn before(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        #[cfg(test)]
        if super::tests::PANIC_IN_RECORDING.with(|p| p.replace(false)) {
            panic!("injected diagnostics panic");
        }
        let ctrl = own_id(hwnd);
        let mouse = match msg {
            WM_LBUTTONDOWN => Some("lbutton_down"),
            WM_LBUTTONUP => Some("lbutton_up"),
            WM_LBUTTONDBLCLK => Some("lbutton_dblclk"),
            _ => None,
        };
        if let Some(message) = mouse {
            let ctx = INPUT.with(Cell::get);
            update(|ctx| {
                if ctx.id != 0 {
                    if ctx.delivered == 0 {
                        ctx.first_ctrl = ctrl;
                    }
                    ctx.delivered += 1;
                }
            });
            // SAFETY: queries of our own window and the thread's capture.
            let (visible, enabled_now, capture) = unsafe {
                (
                    IsWindowVisible(hwnd) != 0,
                    IsWindowEnabled(hwnd) != 0,
                    GetCapture(),
                )
            };
            emit(
                "input_delivered",
                &[
                    ("input", V::U(ctx.id)),
                    (
                        "route",
                        V::W(if ctx.id == 0 { "untracked" } else { ctx.kind }),
                    ),
                    ("msg", V::W(message)),
                    ("ctrl", V::I(ctrl)),
                    ("class", V::W(class_word(hwnd))),
                    ("x", V::I(i64::from((lparam & 0xFFFF) as u16 as i16))),
                    (
                        "y",
                        V::I(i64::from(((lparam >> 16) & 0xFFFF) as u16 as i16)),
                    ),
                    ("keys", V::U(wparam as u64 & 0xFFFF)),
                    ("visible", V::B(visible)),
                    ("enabled", V::B(enabled_now)),
                    ("capture_is_self", V::B(capture == hwnd)),
                ],
            );
            return;
        }
        let input = || V::U(current_input());
        match msg {
            BM_CLICK => {
                let ctx = INPUT.with(Cell::get);
                let route = match ctx.kind {
                    _ if ctx.id == 0 => "direct_send",
                    "mnemonic" => "via_mnemonic",
                    "bm_click_queued" => "queued",
                    _ => "during_mouse_input",
                };
                emit(
                    "bm_click",
                    &[
                        ("input", V::U(ctx.id)),
                        ("ctrl", V::I(ctrl)),
                        ("route", V::W(route)),
                    ],
                );
            }
            WM_CAPTURECHANGED => emit(
                "capture_changed",
                &[
                    ("input", input()),
                    ("ctrl", V::I(ctrl)),
                    ("new_capture_ctrl", V::I(own_id(lparam as HWND))),
                ],
            ),
            WM_SETFOCUS => emit("focus_set", &[("input", input()), ("ctrl", V::I(ctrl))]),
            WM_KILLFOCUS => emit("focus_lost", &[("input", input()), ("ctrl", V::I(ctrl))]),
            WM_ENABLE => emit(
                "enable_changed",
                &[
                    ("input", input()),
                    ("ctrl", V::I(ctrl)),
                    ("enabled", V::B(wparam != 0)),
                ],
            ),
            WM_WINDOWPOSCHANGED if lparam != 0 => {
                // SAFETY: Windows passes a WINDOWPOS for the call.
                let flags = unsafe { (*(lparam as *const WINDOWPOS)).flags };
                if flags & (SWP_SHOWWINDOW | SWP_HIDEWINDOW) != 0 {
                    emit(
                        "visibility_changed",
                        &[
                            ("input", input()),
                            ("ctrl", V::I(ctrl)),
                            ("shown", V::B(flags & SWP_SHOWWINDOW != 0)),
                        ],
                    );
                }
            }
            _ => {}
        }
    }

    fn hit_test(hwnd: HWND, result: isize) {
        let key = (GEN.with(Cell::get), hwnd as usize, result);
        if LAST_HIT.with(|last| last.replace(key)) != key {
            emit(
                "hit_test",
                &[
                    ("input", V::U(current_input())),
                    ("ctrl", V::I(own_id(hwnd))),
                    ("result", V::I(result as i64)),
                ],
            );
        }
    }

    /// A watched window goes: what the diagnostics keep of it goes with it (its handle may be
    /// given to a new window). The dialog's going ends its generation's observation.
    fn destroyed(hwnd: HWND) {
        emit("control_unwatch", &[("ctrl", V::I(own_id(hwnd)))]);
        LAST_HIT.with(|last| {
            if last.get().1 == hwnd as usize {
                last.set((0, 0, 0));
            }
        });
        if hwnd == watched() {
            emit("dialog_unwatch", &[]);
            WATCHED.with(|w| w.set(0));
            GEN.with(|g| g.set(0));
            LAST_HIT.with(|h| h.set((0, 0, 0)));
        }
    }

    #[cfg(test)]
    pub(super) fn last_hit() -> (u64, usize, isize) {
        LAST_HIT.with(Cell::get)
    }
}

#[cfg(test)]
mod tests;
