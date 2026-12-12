//! UAT-06-B2: the diagnostics' session, the evidence a session is (its log and its result file),
//! their cost when off and what they observe of the dialog's input (real windows of the test's own
//! thread; no input is injected anywhere: messages are handed to the test's windows directly).

use super::*;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    /// The next recording of the observing subclass panics (R-4, R2-01).
    pub(super) static PANIC_IN_RECORDING: Cell<bool> = const { Cell::new(false) };
    /// The next step of the watch's enumeration callback panics (R2-05).
    pub(super) static PANIC_IN_ENUM: Cell<bool> = const { Cell::new(false) };
}

/// A file in memory.
#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buf {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
    fn lines(&self) -> Vec<Value> {
        self.text()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// A file whose writes fail once `left` bytes were written.
struct FailAfter {
    inner: Buf,
    left: usize,
}

impl Write for FailAfter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.left {
            return Err(io::Error::other("disk full"));
        }
        self.left -= data.len();
        self.inner.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file whose flush fails once its end record was written (the last line written, then the
/// flush fails).
struct FlushFailsAtEnd(Buf);

impl Write for FlushFailsAtEnd {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.0.text().contains("\"session_end\"") {
            Err(io::Error::other("flush failed"))
        } else {
            Ok(())
        }
    }
}

/// A file whose first write waits until it is let go.
struct Stuck(Buf, Mutex<mpsc::Receiver<()>>);

impl Write for Stuck {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let _ = self.1.lock().unwrap().recv();
        self.0.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file whose writer panics at its first write (the writer thread ends abnormally).
struct Panics;

impl Write for Panics {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("injected writer panic")
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sink(out: impl Write + Send + 'static, queue: usize, cap: u64) -> Sink {
    Sink::with_writer(Box::new(out), queue, cap, spawn_thread).unwrap()
}

fn end_of(lines: &[Value]) -> &Value {
    let last = lines.last().expect("an end record");
    assert_eq!(last["kind"], "session_end", "{last}");
    last
}

fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "memocampus-diag-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Ends `sink`'s session as the tray does, with its result file in a new folder: the outcome,
/// the result file's text (if any) and the folder (removed by the caller).
fn end_session(sink: &Sink, wait: Duration) -> (Outcome, Option<String>, PathBuf) {
    let dir = temp("result");
    let path = dir.join("ui-events-1-1.result.json");
    let outcome = close_and_record(sink, Some(&path), wait, Duration::from_secs(5));
    (outcome, std::fs::read_to_string(&path).ok(), dir)
}

/// A result file as the tray writes it; stopped with the writer's reason `panic_recording`.
fn result_of(log_session: u64, end: &str, drained: bool, stopped: bool) -> String {
    let reason = if stopped { "panic_recording" } else { "none" };
    format!(
        "{{\"writer\":true,\"kind\":\"session_result\",\"format\":{FORMAT},\"session\":{log_session},\
         \"end\":\"{end}\",\"drained\":{drained},\"stopped\":{stopped},\"stop_reason\":\"{reason}\"}}\n"
    )
}

// ---- Events and their words -------------------------------------------------------------------

#[test]
fn an_event_is_one_json_object_of_its_number_generation_and_fixed_words() {
    let event = Event {
        seq: 7,
        t_us: 12,
        thread: 3,
        gen: 2,
        kind: "mouse_down",
        fields: vec![
            ("ctrl", V::I(-2)),
            ("n", V::U(5)),
            ("ok", V::B(true)),
            ("class", V::W("button")),
        ],
    };
    let value: Value = serde_json::from_str(&event.json()).unwrap();
    assert_eq!(value["seq"], 7);
    assert_eq!(value["gen"], 2);
    assert_eq!(value["kind"], "mouse_down");
    assert_eq!(value["ctrl"], -2);
    assert_eq!(value["ok"], true);
    assert_eq!(value["class"], "button");
}

/// No call site can put a runtime text into an event (a second layer: `V` takes `&'static str`).
#[test]
fn no_call_site_records_runtime_text() {
    for (name, source) in [
        ("dialog.rs", include_str!("../dialog.rs")),
        ("ui.rs", include_str!("../ui.rs")),
        ("quit.rs", include_str!("../quit.rs")),
        ("diag.rs", include_str!("../diag.rs")),
    ] {
        for line in source.lines().filter(|line| line.contains("V::W(")) {
            for banned in [
                "format!",
                ".as_str()",
                "to_string",
                "path",
                "token",
                "url",
                "text",
                "leak",
            ] {
                assert!(!line.contains(banned), "{name}: {line}");
            }
        }
    }
}

// ---- Start ------------------------------------------------------------------------------------

#[test]
fn a_started_session_writes_every_event_numbered_and_ends_complete_with_its_result() {
    let buf = Buf::default();
    let sink = sink(buf.clone(), 64, FILE_CAP);
    sink.begin();
    for _ in 0..10 {
        sink.emit("tick", &[("n", V::U(1))]);
    }
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(
        outcome,
        Outcome {
            end: End::Complete,
            drained: true,
            stopped: false,
            recorded: true
        }
    );
    let lines = buf.lines();
    let seqs: Vec<u64> = lines[..11]
        .iter()
        .map(|l| l["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (1..=11).collect::<Vec<_>>());
    assert_eq!(lines[0]["kind"], "session_start");
    let end = end_of(&lines);
    assert_eq!(end["session"], sink.session());
    assert_eq!(end["lossless"], true);
    let result = result.unwrap();
    let audit = audit(&buf.text(), Some(&result));
    assert_eq!(audit.verdict, "complete", "{audit:?}");
    assert_eq!(audit.session, Some(sink.session()));
    // Without its result the same log is not complete evidence (fail-closed).
    let without = super::audit(&buf.text(), None);
    assert_eq!(without.verdict, "incomplete");
    assert_eq!(without.problems, ["no_result"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_cannot_be_made_new_is_a_start_failure() {
    let dir = temp("nofile");
    let missing = dir.join("absent").join("x.jsonl");
    assert_eq!(
        Sink::open(&missing, 8, FILE_CAP).err(),
        Some(StartError::File)
    );
    let existing = dir.join("existing.jsonl");
    std::fs::write(&existing, b"before").unwrap();
    assert_eq!(
        Sink::open(&existing, 8, FILE_CAP).err(),
        Some(StartError::File)
    );
    assert_eq!(std::fs::read(&existing).unwrap(), b"before");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_writer_thread_that_cannot_start_is_a_start_failure() {
    fn refuse(_: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        Err(io::Error::other("no thread"))
    }
    let result = Sink::with_writer(Box::new(Buf::default()), 8, FILE_CAP, refuse);
    assert_eq!(result.err(), Some(StartError::Thread));
}

#[test]
fn a_log_folder_that_is_a_file_or_a_link_is_a_start_failure_and_nothing_is_started() {
    let dir = temp("folder");
    let as_file = dir.join("app-file");
    std::fs::create_dir_all(&as_file).unwrap();
    std::fs::write(as_file.join("logs"), b"").unwrap();
    assert_eq!(start(&as_file).err(), Some(StartError::Folder));

    // A junction (no privilege needed) to a folder elsewhere is never written through.
    let linked = dir.join("app-link");
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(linked.join("logs"))
        .arg(&elsewhere)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if made {
        assert_eq!(start(&linked).err(), Some(StartError::Reparse));
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
    assert!(SINK.get().is_none());
    assert!(!ENABLED.load(Ordering::SeqCst));
    let _ = std::fs::remove_dir(linked.join("logs"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_start_failure_has_a_fixed_word_for_the_person() {
    for error in [
        StartError::Folder,
        StartError::Reparse,
        StartError::File,
        StartError::Thread,
        StartError::AlreadyStarted,
    ] {
        let word = error.word();
        assert!(word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        for lang in [crate::i18n::Lang::Ja, crate::i18n::Lang::En] {
            let text = crate::i18n::fill(
                lang,
                crate::i18n::Key::DiagnosticStartFailed,
                &[("reason", word)],
            );
            assert!(text.contains(word), "{text}");
        }
    }
}

#[test]
fn the_result_file_lies_beside_its_log() {
    let log = Path::new(r"C:\x\logs\ui-events-1797087786-44920.jsonl");
    assert_eq!(
        result_path(log),
        Path::new(r"C:\x\logs\ui-events-1797087786-44920.result.json")
    );
}

// ---- Loss, counted ----------------------------------------------------------------------------

thread_local! {
    static HELD: RefCell<Option<Box<dyn FnOnce() + Send>>> = const { RefCell::new(None) };
}

/// A writer thread that starts only when the test (on the same thread) lets it.
fn held(work: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    HELD.with(|slot| *slot.borrow_mut() = Some(work));
    Ok(())
}

fn release_held() {
    let work = HELD.with(|slot| slot.borrow_mut().take()).unwrap();
    std::thread::spawn(work);
}

#[test]
fn a_full_queue_drops_counts_and_leaves_gaps_the_audit_accounts_for() {
    let buf = Buf::default();
    let sink = Sink::with_writer(Box::new(buf.clone()), 4, FILE_CAP, held).unwrap();
    sink.begin();
    let started = Instant::now();
    for _ in 0..10 {
        sink.emit("tick", &[]);
    }
    assert!(started.elapsed() < Duration::from_secs(1), "never waits");
    assert_eq!(sink.counters().queue_full.load(Ordering::SeqCst), 7);
    release_held();
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(outcome.end, End::Complete);
    let lines = buf.lines();
    let end = end_of(&lines);
    assert_eq!(end["issued"], 11);
    assert_eq!(end["written"], 4);
    assert_eq!(end["queue_full"], 7);
    assert_eq!(end["lossless"], false);
    let audit = audit(&buf.text(), result.as_deref());
    assert_eq!(audit.verdict, "lossy_but_closed", "{audit:?}");
    assert_eq!(audit.missing, 7);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cap_keeps_room_for_its_note_and_the_end_record_and_is_never_lossless() {
    let buf = Buf::default();
    let cap = END_ROOM + 800;
    let sink = sink(buf.clone(), 1024, cap);
    sink.begin();
    for _ in 0..200 {
        sink.emit("tick", &[("n", V::U(123_456))]);
    }
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(outcome.end, End::Complete);
    let text = buf.text();
    assert!(text.len() as u64 <= cap, "{} > {cap}", text.len());
    let lines = buf.lines();
    assert!(lines.iter().any(|l| l["kind"] == "log_cap_reached"));
    let end = end_of(&lines);
    assert_eq!(end["capped"], true);
    assert_eq!(end["lossless"], false);
    let over_cap = end["over_cap"].as_u64().unwrap();
    assert!(over_cap > 0);
    assert_eq!(end["written"].as_u64().unwrap() + over_cap, 201);
    assert_eq!(audit(&text, result.as_deref()).verdict, "lossy_but_closed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_write_failure_is_counted_and_the_end_is_not_reported_as_written() {
    let buf = Buf::default();
    let out = FailAfter {
        inner: buf.clone(),
        left: 400,
    };
    let sink = sink(out, 64, FILE_CAP);
    sink.begin();
    for _ in 0..200 {
        sink.emit("tick", &[("n", V::U(1))]);
    }
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(outcome.end, End::WriteFailed);
    assert!(outcome.recorded);
    assert!(sink.counters().write_failed.load(Ordering::SeqCst) > 0);
    let audit = audit(&buf.text(), result.as_deref());
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert!(audit.problems.contains(&"no_end"));
    assert!(audit.problems.contains(&"end_not_complete"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// R2-02: the end record is in the log, its flush failed: the log alone looks ended; its result
/// says it was not.
#[test]
fn a_flush_failure_after_the_end_record_is_never_success() {
    let buf = Buf::default();
    let sink = sink(FlushFailsAtEnd(buf.clone()), 64, FILE_CAP);
    sink.begin();
    sink.emit("tick", &[]);
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(outcome.end, End::WriteFailed);
    assert!(buf.text().contains("\"session_end\""));
    let result = result.unwrap();
    assert!(result.contains("\"end\":\"write_failed\""), "{result}");
    let audit = audit(&buf.text(), Some(&result));
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert_eq!(audit.problems, ["end_not_complete"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// R2-02: the end is waited for a bounded time; a writer that writes its end record after that
/// never makes the session complete.
#[test]
fn an_end_answered_late_is_cut_off_within_its_bound_and_a_late_end_record_changes_nothing() {
    let buf = Buf::default();
    let (release, wait) = mpsc::channel();
    let sink = sink(Stuck(buf.clone(), Mutex::new(wait)), 64, FILE_CAP);
    sink.begin();
    let started = Instant::now();
    let (outcome, result, dir) = end_session(&sink, Duration::from_millis(100));
    assert_eq!(outcome.end, End::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    // Let the writer go: it writes its first event and then its end record, late.
    drop(release);
    let until = Instant::now() + Duration::from_secs(5);
    while !buf.text().contains("\"session_end\"") {
        assert!(Instant::now() < until, "the late end record");
        std::thread::sleep(Duration::from_millis(5));
    }
    let audit = audit(&buf.text(), result.as_deref());
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert_eq!(audit.problems, ["end_not_complete"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_writer_that_ends_abnormally_is_a_lost_writer() {
    let sink = sink(Panics, 64, FILE_CAP);
    sink.begin();
    let until = Instant::now() + Duration::from_secs(5);
    // The writer panics at its first write and is gone.
    while sink.flush(Duration::from_millis(50)).is_some() {
        assert!(Instant::now() < until);
    }
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(1));
    assert_eq!(outcome.end, End::WriterLost);
    let audit = audit("", result.as_deref());
    assert_eq!(
        audit.verdict, "inconsistent",
        "nothing of it is evidence: {audit:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R2-02: an event still being handed over when the end stopped waiting for it: not drained, not
/// lossless, never complete.
#[test]
fn a_hand_over_not_drained_in_time_is_never_complete() {
    let buf = Buf::default();
    let sink = sink(buf.clone(), 64, FILE_CAP);
    sink.begin();
    sink.counters.in_flight.fetch_add(1, Ordering::SeqCst);
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(1));
    assert_eq!(outcome.end, End::Complete);
    assert!(!outcome.drained);
    let lines = buf.lines();
    assert_eq!(end_of(&lines)["inflight_timeout"], true);
    assert_eq!(end_of(&lines)["lossless"], false);
    let audit = audit(&buf.text(), result.as_deref());
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert!(audit.problems.contains(&"not_drained"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// R2-01: the diagnostics stopped (a panic of theirs) and even their stop event was lost (no room
/// in the queue): the end record and the result still say so; never complete.
#[test]
fn a_stop_whose_event_was_lost_is_still_known_at_the_end() {
    let buf = Buf::default();
    let sink = Arc::new(Sink::with_writer(Box::new(buf.clone()), 1, FILE_CAP, held).unwrap());
    sink.begin(); // fills the queue
    TEST_SINK.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&sink)));
    guarded_as("panic_recording", || panic!("injected"));
    assert!(!enabled());
    release_held();
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert!(outcome.stopped);
    let lines = buf.lines();
    assert!(lines.iter().all(|l| l["kind"] != "diag_disabled"));
    let end = end_of(&lines);
    assert_eq!(end["stopped"], true);
    assert_eq!(end["stop_reason"], "panic_recording");
    assert_eq!(end["lossless"], false);
    let result = result.unwrap();
    assert!(result.contains("\"stopped\":true"), "{result}");
    let audit = audit(&buf.text(), Some(&result));
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert!(audit.problems.contains(&"stopped"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_after_the_close_are_refused_and_counted_and_the_end_holds_the_final_counts() {
    let buf = Buf::default();
    let sink = Arc::new(sink(buf.clone(), 100_000, FILE_CAP));
    sink.begin();
    // Several threads: numbers interleave across threads; within each they only grow.
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || {
                for _ in 0..500 {
                    sink.emit("tick", &[]);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
    assert_eq!(outcome.end, End::Complete);
    sink.emit("late", &[]);
    assert_eq!(sink.counters().after_close.load(Ordering::SeqCst), 1);
    let lines = buf.lines();
    let end = end_of(&lines);
    assert_eq!(end["issued"], 2001);
    assert_eq!(end["written"], 2001);
    assert_eq!(audit(&buf.text(), result.as_deref()).verdict, "complete");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- The audit (R2-03) ------------------------------------------------------------------------

/// A well-formed session of session 77: its first event, events of two threads, its end record;
/// and its result.
fn good() -> (Vec<String>, String) {
    let start = format!(
        "{{\"seq\":1,\"t_us\":0,\"thread\":1,\"gen\":0,\"kind\":\"session_start\",\"format\":{FORMAT},\
         \"session\":77,\"pid\":5,\"queue_cap\":8,\"file_cap\":9,\"version\":\"0.2.0\"}}"
    );
    let ev = |seq: u64, thread: u64| {
        format!("{{\"seq\":{seq},\"t_us\":1,\"thread\":{thread},\"gen\":1,\"kind\":\"x\"}}")
    };
    let lines = vec![
        start,
        ev(3, 2),
        ev(2, 1),
        ev(4, 1),
        end(4, 4, 0, false, false, true),
    ];
    (lines, result_of(77, "complete", true, false))
}

fn end(
    issued: u64,
    written: u64,
    queue_full: u64,
    capped: bool,
    stopped: bool,
    lossless: bool,
) -> String {
    let reason = if stopped { "panic_recording" } else { "none" };
    format!(
        "{{\"writer\":true,\"kind\":\"session_end\",\"session\":77,\"issued\":{issued},\
         \"written\":{written},\"queue_full\":{queue_full},\"over_cap\":0,\"write_failed\":0,\
         \"flush_failed\":0,\"after_close\":0,\"inflight_timeout\":false,\"capped\":{capped},\
         \"stopped\":{stopped},\"stop_reason\":\"{reason}\",\"lossless\":{lossless}}}"
    )
}

fn check(lines: &[String], result: Option<&str>) -> Audit {
    let mut text = lines.join("\n");
    text.push('\n');
    audit(&text, result)
}

#[test]
fn a_well_formed_session_is_complete_with_threads_interleaved() {
    let (lines, result) = good();
    let audit = check(&lines, Some(&result));
    assert_eq!(audit.verdict, "complete", "{audit:?}");
    assert!(audit.problems.is_empty());
}

#[test]
fn the_audit_refuses_every_contradiction_and_fills_in_nothing() {
    let (good_lines, result) = good();
    let with = |change: &dyn Fn(&mut Vec<String>)| {
        let mut lines = good_lines.clone();
        change(&mut lines);
        lines
    };
    let cases: Vec<(&str, Vec<String>, &str)> = vec![
        (
            "start twice",
            with(&|l| l.insert(1, l[0].replace("\"seq\":1", "\"seq\":5"))),
            "start_count",
        ),
        (
            "no start",
            with(&|l| {
                l.remove(0);
            }),
            "no_start",
        ),
        (
            "start field missing",
            with(&|l| l[0] = l[0].replace(",\"pid\":5", "")),
            "start_field",
        ),
        (
            "start field of another type",
            with(&|l| l[0] = l[0].replace("\"session\":77", "\"session\":\"77\"")),
            "start_field",
        ),
        ("end twice", with(&|l| l.push(l[4].clone())), "end_count"),
        (
            "end field missing",
            with(&|l| l[4] = l[4].replace(",\"flush_failed\":0", "")),
            "end_field",
        ),
        (
            "end field of another type",
            with(&|l| l[4] = l[4].replace("\"lossless\":true", "\"lossless\":1")),
            "end_field",
        ),
        (
            "event field missing",
            with(&|l| l[1] = l[1].replace(",\"thread\":2", "")),
            "event_field",
        ),
        (
            "session of the end differs",
            with(&|l| l[4] = l[4].replace("\"session\":77", "\"session\":78")),
            "session_mismatch",
        ),
        (
            "number twice",
            with(&|l| l.insert(3, l[2].clone())),
            "duplicate_seq",
        ),
        (
            "gap not counted",
            with(&|l| {
                l.remove(1);
                l[3] = end(4, 3, 0, false, false, false);
            }),
            "unexplained_gap",
        ),
        (
            "issued below the events",
            with(&|l| l[4] = end(3, 4, 0, false, false, false)),
            "seq_beyond_issued",
        ),
        (
            "out of order within a thread",
            with(&|l| l.swap(2, 3)),
            "thread_order",
        ),
        (
            "event after the end",
            with(&|l| {
                l.push("{\"seq\":5,\"t_us\":1,\"thread\":1,\"gen\":1,\"kind\":\"x\"}".into())
            }),
            "event_after_end",
        ),
        (
            "line cut off",
            with(&|l| l.insert(4, "{\"seq\":5,\"t_us\":1".into())),
            "bad_json",
        ),
        (
            "written does not match",
            with(&|l| l[4] = end(4, 3, 0, false, false, false)),
            "written_mismatch",
        ),
        (
            "capped yet lossless",
            with(&|l| l[4] = end(4, 4, 0, true, false, true)),
            "lossless_contradiction",
        ),
        (
            "lossless with a loss",
            with(&|l| {
                l.remove(1);
                l[3] = end(4, 3, 1, false, false, true);
            }),
            "lossless_contradiction",
        ),
        (
            "flush failed yet lossless",
            with(&|l| l[4] = l[4].replace("\"flush_failed\":0", "\"flush_failed\":1")),
            "lossless_contradiction",
        ),
        (
            "stopped yet lossless",
            with(&|l| l[4] = end(4, 4, 0, false, true, true)),
            "lossless_contradiction",
        ),
        (
            "a stop event, the end not stopped",
            with(&|l| {
                l[3] = "{\"seq\":4,\"t_us\":1,\"thread\":1,\"gen\":1,\"kind\":\"diag_disabled\",\"reason\":\"panic\"}".into();
            }),
            "stop_contradiction",
        ),
        (
            "a cap note, the end not capped",
            with(&|l| {
                l.insert(4, "{\"writer\":true,\"kind\":\"log_cap_reached\",\"cap_bytes\":9,\"first_lost_seq\":5}".into())
            }),
            "cap_contradiction",
        ),
    ];
    for (name, lines, problem) in cases {
        let audit = check(&lines, Some(&result));
        assert_eq!(audit.verdict, "inconsistent", "{name}: {audit:?}");
        assert!(audit.problems.contains(&problem), "{name}: {audit:?}");
    }
    // A last line without its line end: cut off.
    let text = good_lines.join("\n");
    let audit = audit(&text, Some(&result));
    assert_eq!(audit.verdict, "inconsistent");
    assert!(audit.problems.contains(&"partial_line"));
}

#[test]
fn the_audit_takes_the_result_as_the_end_and_fails_closed_without_it() {
    let (lines, _) = good();
    for (result, problem) in [
        (None, "no_result"),
        (
            Some("{\"writer\":true,\"kind\":\"session_result\"".to_owned()),
            "bad_result",
        ),
        (
            Some(result_of(77, "timed_out", true, false)),
            "end_not_complete",
        ),
        (
            Some(result_of(77, "writer_lost", true, false)),
            "end_not_complete",
        ),
        (Some(result_of(77, "complete", false, false)), "not_drained"),
        (
            Some(result_of(77, "complete", true, false).replace(",\"drained\":true", "")),
            "result_field",
        ),
    ] {
        let audit = check(&lines, result.as_deref());
        assert_eq!(audit.verdict, "incomplete", "{problem}: {audit:?}");
        assert!(audit.problems.contains(&problem), "{audit:?}");
    }
    // Another session's result: the two were taken for each other.
    let audit = check(&lines, Some(&result_of(78, "complete", true, false)));
    assert_eq!(audit.verdict, "inconsistent");
    assert!(audit.problems.contains(&"result_session_mismatch"));
    // A stopped session with an ended result: still not complete.
    let mut stopped = lines.clone();
    stopped[4] = end(4, 4, 0, false, true, false);
    let audit = check(&stopped, Some(&result_of(77, "complete", true, true)));
    assert_eq!(audit.verdict, "incomplete", "{audit:?}");
    assert!(audit.problems.contains(&"stopped"));
}

/// R3-01: the result's stop state is required, of its type, one the diagnostics write, and the
/// same as the end record's; nothing of it is filled in.
#[test]
fn the_audit_checks_the_results_stop_state_against_its_end() {
    let (lines, result) = good();
    // 1. The writer's own stop state: complete.
    assert_eq!(check(&lines, Some(&result)).verdict, "complete");
    let bad = |result: String, problem: &str| {
        let audit = check(&lines, Some(&result));
        assert_ne!(audit.verdict, "complete", "{problem}: {audit:?}");
        assert!(audit.problems.contains(&problem), "{problem}: {audit:?}");
    };
    // 2. Missing; 3. of another type.
    bad(
        result.replace(",\"stop_reason\":\"none\"", ""),
        "result_field",
    );
    bad(
        result.replace("\"stop_reason\":\"none\"", "\"stop_reason\":0"),
        "result_field",
    );
    bad(
        result.replace("\"stop_reason\":\"none\"", "\"stop_reason\":null"),
        "result_field",
    );
    // 4. Not stopped, with a reason; stopped without one; a reason the writer never writes.
    bad(
        result.replace(
            "\"stop_reason\":\"none\"",
            "\"stop_reason\":\"panic_recording\"",
        ),
        "result_stop_contradiction",
    );
    bad(
        result.replace("\"stopped\":false", "\"stopped\":true"),
        "result_stop_contradiction",
    );
    bad(
        result.replace("\"stop_reason\":\"none\"", "\"stop_reason\":\"other\""),
        "result_stop_contradiction",
    );
    // 5. Stopped in both, for different reasons.
    let mut stopped = lines.clone();
    stopped[4] = end(4, 4, 0, false, true, false);
    let other =
        result_of(77, "complete", true, true).replace("panic_recording", "panic_enum_callback");
    let audit = check(&stopped, Some(&other));
    assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
    assert!(audit.problems.contains(&"stop_mismatch"));
    // 6. Stopped in one of the two only (either way).
    bad(result_of(77, "complete", true, true), "stop_mismatch");
    let audit = check(&stopped, Some(&result));
    assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
    assert!(audit.problems.contains(&"stop_mismatch"));
    // The end record's own stop state is checked the same way.
    let mut odd = lines.clone();
    odd[4] = odd[4].replace(
        "\"stop_reason\":\"none\"",
        "\"stop_reason\":\"panic_recording\"",
    );
    let audit = check(&odd, Some(&result));
    assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
    assert!(audit.problems.contains(&"stop_contradiction"));
}

/// R3-02 A: the first event is the log's first record; threads may still interleave after it.
#[test]
fn the_first_event_must_be_the_first_record() {
    let (lines, result) = good();
    // Interleaved threads after it (thread 2's number 3 before thread 1's number 2): complete.
    assert_eq!(check(&lines, Some(&result)).verdict, "complete");
    // Another thread's event before it.
    let mut early = lines.clone();
    let event = early.remove(1);
    early.insert(0, event);
    let audit = check(&early, Some(&result));
    assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
    assert!(audit.problems.contains(&"start_not_first"));
}

/// R3-02 B: lost-event counts that do not fit are a contradiction, never a wrapped sum (no panic
/// in a debug build, no false match in a release build); counts that fit are accounted as before.
#[test]
fn lost_event_counts_out_of_range_are_refused() {
    let (lines, result) = good();
    let mut huge = lines.clone();
    huge.remove(1);
    // queue_full + over_cap wraps to 1 (= the one missing number) if added unchecked.
    huge[3] = end(4, 3, u64::MAX, false, false, false).replace("\"over_cap\":0", "\"over_cap\":2");
    let audit = check(&huge, Some(&result));
    assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
    assert!(audit.problems.contains(&"count_overflow"));
    for (queue_full, write_failed) in [(u64::MAX, u64::MAX), (1, u64::MAX)] {
        let mut wide = lines.clone();
        wide.remove(1);
        wide[3] = end(4, 3, queue_full, false, false, false).replace(
            "\"write_failed\":0",
            &format!("\"write_failed\":{write_failed}"),
        );
        let audit = check(&wide, Some(&result));
        assert_eq!(audit.verdict, "inconsistent", "{audit:?}");
        assert!(audit.problems.contains(&"count_overflow"));
    }
    // The same loss, counted rightly: lossy but closed.
    let mut counted = lines.clone();
    counted.remove(1);
    counted[3] = end(4, 3, 1, false, false, false);
    assert_eq!(check(&counted, Some(&result)).verdict, "lossy_but_closed");
}

// ---- Off costs nothing (B2-04) ------------------------------------------------------------------

#[test]
fn off_evaluates_nothing_and_makes_no_span() {
    assert!(!enabled());
    let evaluated = Cell::new(0);
    let value = || {
        evaluated.set(evaluated.get() + 1);
        V::U(1)
    };
    crate::diag_event!("x", "n" => value());
    let span = crate::diag_span!("a", "b", "n" => value());
    assert!(span.is_none());
    assert_eq!(evaluated.get(), 0);
}

// ---- The dialog's windows and input (B2-01, B2-05, R-4) ------------------------------------------

mod windows {
    use super::*;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, ReleaseCapture};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, RegisterClassW,
        SendMessageW, MSG, WM_COMMAND, WM_GETTEXTLENGTH, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_NCHITTEST, WM_SYSCHAR, WNDCLASSW, WS_CHILD, WS_POPUP, WS_VISIBLE,
    };

    const BM_CLICK: u32 = 0x00F5;

    unsafe extern "system" fn test_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_COMMAND {
            // As the settings dialog's procedure does.
            crate::diag::command_reached((w & 0xFFFF) as i32, ((w >> 16) & 0xFFFF) as u64);
        }
        // SAFETY: the default handling of our own window's message.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn class() -> Vec<u16> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        let name = wide("MemocampusDiagTest");
        ONCE.call_once(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(test_proc),
                // SAFETY: this module's handle.
                hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
                lpszClassName: name.as_ptr(),
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: a class description with a name that lives for the call.
            unsafe { RegisterClassW(&class) };
        });
        name
    }

    fn make(class: &[u16], text: &str, parent: HWND, id: isize, style: u32, r: [i32; 4]) -> HWND {
        let text = wide(text);
        // SAFETY: a window of the test's own thread; names that live for the call.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                text.as_ptr(),
                style,
                r[0],
                r[1],
                r[2],
                r[3],
                parent,
                id as _,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        hwnd
    }

    /// A hidden dialog of the test's thread: the container 102 holding the buttons 1105 and 1106,
    /// as the settings dialog's Access page holds them in its tab control.
    struct Dialog {
        dialog: HWND,
        container: HWND,
        execute: HWND,
        back: HWND,
    }

    impl Dialog {
        fn new() -> Dialog {
            let ours = class();
            let button = wide("BUTTON");
            let dialog = make(
                &ours,
                "",
                std::ptr::null_mut(),
                0,
                WS_POPUP,
                [0, 0, 400, 300],
            );
            let container = make(
                &ours,
                "",
                dialog,
                102,
                WS_CHILD | WS_VISIBLE,
                [10, 10, 380, 280],
            );
            let execute = make(
                &button,
                "OK",
                container,
                1105,
                WS_CHILD | WS_VISIBLE,
                [20, 20, 100, 30],
            );
            let back = make(
                &button,
                "Back",
                container,
                1106,
                WS_CHILD | WS_VISIBLE,
                [140, 20, 100, 30],
            );
            Dialog {
                dialog,
                container,
                execute,
                back,
            }
        }

        /// A mouse message at a point of the dialog's client area, put to `receiver` as Windows
        /// would (its own client coordinates; the cursor's screen position).
        fn mouse(&self, receiver: HWND, message: u32, x: i32, y: i32) -> MSG {
            let mut screen = POINT { x, y };
            let mut local = POINT { x, y };
            // SAFETY: our own windows; points of ours.
            unsafe {
                ClientToScreen(self.dialog, &mut screen);
                windows_sys::Win32::Graphics::Gdi::MapWindowPoints(
                    self.dialog,
                    receiver,
                    &mut local,
                    1,
                );
            }
            MSG {
                hwnd: receiver,
                message,
                wParam: 1,
                lParam: ((local.y as u16 as isize) << 16) | (local.x as u16 as isize),
                time: 0,
                pt: screen,
            }
        }
    }

    impl Drop for Dialog {
        fn drop(&mut self) {
            // SAFETY: our own window (and its children with it).
            unsafe {
                ReleaseCapture();
                DestroyWindow(self.dialog);
            }
        }
    }

    /// Runs `work` with a test sink of this thread; the events it recorded, in order.
    fn traced(work: impl FnOnce()) -> Vec<Value> {
        traced_session(work).0
    }

    /// `traced`, with the session's log, outcome and result file as the tray ends it.
    fn traced_session(work: impl FnOnce()) -> (Vec<Value>, String, Outcome, Option<String>) {
        let buf = Buf::default();
        let sink = Arc::new(super::sink(buf.clone(), 100_000, FILE_CAP));
        sink.begin();
        TEST_SINK.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&sink)));
        work();
        TEST_SINK.with(|slot| slot.borrow_mut().take());
        let (outcome, result, dir) = end_session(&sink, Duration::from_secs(5));
        assert_eq!(outcome.end, End::Complete);
        let _ = std::fs::remove_dir_all(&dir);
        (buf.lines(), buf.text(), outcome, result)
    }

    fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
        events.iter().filter(|e| e["kind"] == kind).collect()
    }

    fn target(events: &[Value], input: u64, id: i64) -> &Value {
        events
            .iter()
            .find(|e| e["kind"] == "input_target" && e["input"] == input && e["target"] == id)
            .unwrap_or_else(|| panic!("no target {id} for input {input}"))
    }

    // Centre of 1105 in dialog client coordinates: container at (10, 10), button at (20, 20).
    const EXEC_X: i32 = 10 + 20 + 50;
    const EXEC_Y: i32 = 10 + 20 + 15;

    #[test]
    fn a_click_given_to_the_button_is_received_delivered_and_on_target() {
        let events = traced(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 41);
            let msg = d.mouse(d.execute, WM_LBUTTONDOWN, EXEC_X, EXEC_Y);
            let scope = crate::diag::input_begin(d.dialog, &msg).expect("an input");
            // SAFETY: a message for our own window, handed over as the loop does.
            unsafe { DispatchMessageW(&msg) };
            drop(scope);
        });
        let received = of(&events, "input_received")[0];
        assert_eq!(received["route"], "mouse");
        assert_eq!(received["receiver_ctrl"], 1105);
        assert_eq!(received["x"], EXEC_X);
        assert_eq!(received["y"], EXEC_Y);
        assert_eq!(received["cursor_agrees"], true);
        assert_eq!(received["gen"], 41);
        let input = received["input"].as_u64().unwrap();
        let exec = target(&events, input, 1105);
        assert_eq!(exec["inside"], true);
        assert_eq!(exec["verdict"], "on_target");
        assert_eq!(exec["chain_enabled"], true);
        assert_eq!(exec["p1_ctrl"], 102);
        assert_eq!(exec["p1_enabled"], true);
        assert_eq!(exec["p2_ctrl"], 0);
        assert_eq!(
            (exec["x"].as_i64(), exec["y"].as_i64()),
            (Some(30), Some(30))
        );
        assert_eq!(target(&events, input, 1106)["verdict"], "elsewhere");
        let delivered = of(&events, "input_delivered");
        assert_eq!(delivered.len(), 1, "{delivered:?}");
        assert_eq!(delivered[0]["input"], input);
        assert_eq!(delivered[0]["ctrl"], 1105);
        let done = of(&events, "input_done")[0];
        assert_eq!(done["delivered"], 1);
        assert_eq!(done["first_delivered_ctrl"], 1105);
    }

    /// The disabled parent (the leading candidate of UAT-06-B2): the point is inside the button,
    /// Windows gives it to the dialog, and the log says so, with the parent that is disabled.
    #[test]
    fn a_click_inside_the_button_given_to_another_window_is_a_missed_target_with_its_disabled_parent(
    ) {
        let events = traced(|| {
            let d = Dialog::new();
            // SAFETY: our own window.
            unsafe { EnableWindow(d.container, 0) };
            crate::diag::watch_window(d.dialog, 5);
            let msg = d.mouse(d.dialog, WM_LBUTTONDOWN, EXEC_X, EXEC_Y);
            let scope = crate::diag::input_begin(d.dialog, &msg).unwrap();
            // SAFETY: as above.
            unsafe { DispatchMessageW(&msg) };
            drop(scope);
        });
        let received = of(&events, "input_received")[0];
        assert_eq!(received["receiver_ctrl"], 0);
        let input = received["input"].as_u64().unwrap();
        let exec = target(&events, input, 1105);
        assert_eq!(exec["inside"], true);
        assert_eq!(exec["verdict"], "missed_target");
        assert_eq!(exec["enabled"], true, "the button itself is enabled");
        assert_eq!(exec["p1_ctrl"], 102);
        assert_eq!(exec["p1_enabled"], false);
        assert_eq!(exec["chain_enabled"], false);
        let done = of(&events, "input_done")[0];
        assert_eq!(done["first_delivered_ctrl"], 0);
        assert_eq!(done["command_reached"], false);
    }

    /// A click (down and up) on the button reaches its parent as a command, recorded with the
    /// input it came of.
    #[test]
    fn a_mouse_click_is_correlated_with_the_command_it_caused() {
        let events = traced(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 1);
            for message in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                let msg = d.mouse(d.execute, message, EXEC_X, EXEC_Y);
                let scope = crate::diag::input_begin(d.dialog, &msg).unwrap();
                // SAFETY: as above.
                unsafe { DispatchMessageW(&msg) };
                drop(scope);
            }
        });
        let done = of(&events, "input_done");
        assert_eq!(done.len(), 2);
        assert_eq!(done[0]["command_reached"], false, "{:?}", done[0]);
        assert_eq!(done[1]["command_reached"], true, "{:?}", done[1]);
        assert_eq!(done[1]["command_ctrl"], 1105);
        assert_eq!(done[1]["command_code"], 0, "BN_CLICKED");
    }

    #[test]
    fn a_bm_click_is_told_apart_by_its_path() {
        let events = traced(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 1);
            // Sent straight to the window: no input of the loop.
            // SAFETY: our own window.
            unsafe { SendMessageW(d.back, BM_CLICK, 0, 0) };
            // A mnemonic the loop took, whose handling clicks the button (as IsDialogMessage does).
            let key = MSG {
                hwnd: d.execute,
                message: WM_SYSCHAR,
                ..unsafe { std::mem::zeroed() }
            };
            let scope = crate::diag::input_begin(d.dialog, &key).unwrap();
            // SAFETY: as above.
            unsafe { SendMessageW(d.execute, BM_CLICK, 0, 0) };
            drop(scope);
            // A BM_CLICK posted to the queue and taken by the loop.
            let queued = MSG {
                hwnd: d.execute,
                message: BM_CLICK,
                ..unsafe { std::mem::zeroed() }
            };
            let scope = crate::diag::input_begin(d.dialog, &queued).unwrap();
            // SAFETY: as above.
            unsafe { DispatchMessageW(&queued) };
            drop(scope);
        });
        let paths: Vec<_> = of(&events, "bm_click")
            .iter()
            .map(|e| e["route"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(paths, ["direct_send", "via_mnemonic", "queued"]);
        let received = of(&events, "input_received");
        assert_eq!(received[0]["route"], "mnemonic");
        assert!(received[0].get("x").is_none(), "no point for a key");
        assert_eq!(received[1]["route"], "bm_click_queued");
        // The mouse messages a BM_CLICK sends itself are delivered with its input (none for the
        // direct send).
        let delivered = of(&events, "input_delivered");
        assert!(delivered.iter().any(|e| e["route"] == "untracked"));
        assert!(delivered.iter().any(|e| e["route"] == "mnemonic"));
        let done = of(&events, "input_done");
        assert!(
            done.iter().all(|e| e["command_reached"] == true),
            "{done:?}"
        );
    }

    #[test]
    fn a_message_for_a_window_outside_the_dialog_or_while_off_is_no_input() {
        let d = Dialog::new();
        let other = Dialog::new();
        // Off: nothing is looked at.
        let msg = d.mouse(d.execute, WM_LBUTTONDOWN, EXEC_X, EXEC_Y);
        assert!(crate::diag::input_begin(d.dialog, &msg).is_none());
        let events = traced(|| {
            crate::diag::watch_window(d.dialog, 2);
            let foreign = other.mouse(other.execute, WM_LBUTTONDOWN, EXEC_X, EXEC_Y);
            assert!(crate::diag::input_begin(d.dialog, &foreign).is_none());
            // A dialog not watched (another generation's): none either.
            let msg = other.mouse(other.execute, WM_LBUTTONDOWN, EXEC_X, EXEC_Y);
            assert!(crate::diag::input_begin(other.dialog, &msg).is_none());
        });
        assert!(of(&events, "input_received").is_empty());
    }

    #[test]
    fn each_dialog_generation_is_its_own_and_its_end_clears_what_was_kept() {
        let events = traced(|| {
            let first = Dialog::new();
            crate::diag::watch_window(first.dialog, 7);
            // SAFETY: our own window: a hit test, recorded once.
            unsafe {
                SendMessageW(first.execute, WM_NCHITTEST, 0, 0);
                SendMessageW(first.execute, WM_NCHITTEST, 0, 0);
            }
            assert_ne!(super::super::win::last_hit(), (0, 0, 0));
            drop(first);
            assert_eq!(super::super::win::last_hit(), (0, 0, 0));
            crate::diag_event!("between");
            let second = Dialog::new();
            crate::diag::watch_window(second.dialog, 8);
            // SAFETY: as above.
            unsafe { SendMessageW(second.execute, WM_NCHITTEST, 0, 0) };
            // The same window watched again for a new generation (a handle given again): its first
            // hit test is written again.
            crate::diag::watch_window(second.dialog, 9);
            // SAFETY: as above.
            unsafe { SendMessageW(second.execute, WM_NCHITTEST, 0, 0) };
        });
        let hits = of(&events, "hit_test");
        let gens: Vec<_> = hits.iter().map(|e| e["gen"].as_u64().unwrap()).collect();
        assert_eq!(gens, [7, 8, 9]);
        let unwatch = of(&events, "dialog_unwatch");
        assert_eq!(unwatch[0]["gen"], 7);
        assert_eq!(
            of(&events, "between")[0]["gen"],
            0,
            "no generation after its end"
        );
        let summaries = of(&events, "watch_summary");
        assert!(summaries
            .iter()
            .all(|s| s["attached"] == 4 && s["failed"] == 0));
    }

    #[test]
    fn the_probes_own_calls_are_not_recorded() {
        let events = traced(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 1);
            super::super::win::probing(|| {
                // SAFETY: our own window.
                unsafe { SendMessageW(d.execute, WM_NCHITTEST, 0, 0) };
            });
        });
        assert!(of(&events, "hit_test").is_empty());
    }

    /// R-4: a panic of the recording never leaves the window procedure; the message is handled as
    /// without diagnostics, and they are off from then on.
    #[test]
    fn a_panic_while_recording_turns_them_off_and_the_message_is_still_handled() {
        let d = Dialog::new();
        let (events, log, outcome, result) = traced_session(|| {
            crate::diag::watch_window(d.dialog, 1);
            PANIC_IN_RECORDING.with(|p| p.set(true));
            // SAFETY: our own window.
            let length = unsafe { SendMessageW(d.execute, WM_GETTEXTLENGTH, 0, 0) };
            assert_eq!(length, 2, "the button's own answer");
            assert!(!enabled());
            // SAFETY: as above.
            unsafe { SendMessageW(d.execute, WM_NCHITTEST, 0, 0) };
        });
        assert_eq!(of(&events, "diag_disabled").len(), 1);
        assert!(of(&events, "hit_test").is_empty());
        // R2-01: a session whose observation stopped is never complete evidence, though nothing
        // numbered was lost.
        assert!(outcome.stopped);
        let end = events.last().unwrap();
        assert_eq!(end["stopped"], true);
        assert_eq!(end["stop_reason"], "panic_recording");
        assert_eq!(end["lossless"], false);
        assert_eq!(end["issued"], end["written"]);
        let audit = audit(&log, result.as_deref());
        assert_eq!(audit.verdict, "incomplete", "{audit:?}");
        assert!(audit.problems.contains(&"stopped"));
        assert!(!coverage(&log, 1).ok);
        // The subclass is still there (removed at the window's end) and hands every message on.
        // SAFETY: as above.
        assert_eq!(
            unsafe { SendMessageW(d.execute, WM_GETTEXTLENGTH, 0, 0) },
            2
        );
    }

    /// The admin decision of an input is carried to the request the UI makes of it.
    #[test]
    fn an_admin_request_carries_the_input_that_asked_for_it() {
        let events = traced(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 3);
            let key = MSG {
                hwnd: d.execute,
                message: WM_SYSCHAR,
                ..unsafe { std::mem::zeroed() }
            };
            let scope = crate::diag::input_begin(d.dialog, &key).unwrap();
            crate::diag::admin_decision(Some(0), "confirmed_ask_posted", "decided");
            drop(scope);
            // Later, the UI takes the request and hands it over.
            let cause = crate::diag::take_ask_input(3);
            let _cause = crate::diag::SendCause::set(cause);
            crate::diag::op_enqueue("admin_grant", 4242);
        });
        let input = of(&events, "input_received")[0]["input"].as_u64().unwrap();
        let decision = of(&events, "admin_button_decision")[0];
        assert_eq!(decision["input"], input);
        assert_eq!(of(&events, "input_done")[0]["ask_posted"], true);
        let op = of(&events, "op_enqueue")[0];
        assert_eq!(op["cause_input"], input);
        assert_eq!(op["corr"], 4242);
    }

    fn ask(d: &Dialog) {
        let key = MSG {
            hwnd: d.execute,
            message: WM_SYSCHAR,
            ..unsafe { std::mem::zeroed() }
        };
        let scope = crate::diag::input_begin(d.dialog, &key).unwrap();
        crate::diag::admin_decision(Some(0), "confirmed_ask_posted", "decided");
        drop(scope);
    }

    /// R2-04: the input of a request is taken only with its own generation's request; an event of
    /// an earlier generation leaves it, and the right one still finds it.
    #[test]
    fn an_earlier_generations_event_never_takes_the_input_of_a_later_request() {
        let events = traced(|| {
            let old = Dialog::new();
            crate::diag::watch_window(old.dialog, 4);
            drop(old);
            let new = Dialog::new();
            crate::diag::watch_window(new.dialog, 5);
            ask(&new);
            // The old generation's event comes first: nothing of generation 5 is taken.
            assert_eq!(crate::diag::take_ask_input(4), None);
            let cause = crate::diag::take_ask_input(5);
            assert!(cause.is_some());
            let _cause = crate::diag::SendCause::set(cause);
            crate::diag::op_enqueue("admin_grant", 9);
            // Taken once.
            assert_eq!(crate::diag::take_ask_input(5), None);
            // A later generation's ask replaces an earlier one, as the dialog's request does.
            ask(&new);
            let third = Dialog::new();
            crate::diag::watch_window(third.dialog, 6);
            ask(&third);
            assert_eq!(crate::diag::take_ask_input(5), None);
            assert!(crate::diag::take_ask_input(6).is_some());
        });
        let inputs: Vec<_> = of(&events, "input_received")
            .iter()
            .map(|e| (e["gen"].as_u64().unwrap(), e["input"].as_u64().unwrap()))
            .collect();
        let op = of(&events, "op_enqueue")[0];
        assert_eq!(op["corr"], 9);
        assert_eq!(op["cause_input"], inputs[0].1);
        assert_eq!(inputs[0].0, 5);
    }

    /// R2-04: in the UI, the input is taken only after this generation's request was taken.
    #[test]
    fn the_ui_takes_the_requests_input_only_after_taking_the_request() {
        let ui = include_str!("../ui.rs");
        let body = &ui[ui.find("fn take_dialog_admin").unwrap()..];
        let body = &body[..body.find("\n    fn ").unwrap()];
        let taken = body.find("dialog::take_admin(generation)").unwrap();
        let input = body.find("take_ask_input(generation)").unwrap();
        assert!(taken < input, "{body}");
    }

    /// R2-05: a panic inside the watch's enumeration callback never reaches Windows; the session
    /// is marked stopped, the dialog works on and goes cleanly.
    #[test]
    fn a_panic_in_the_enumeration_callback_stops_the_diagnostics_and_nothing_else() {
        let d = Dialog::new();
        let (events, log, outcome, result) = traced_session(|| {
            PANIC_IN_ENUM.with(|p| p.set(true));
            crate::diag::watch_window(d.dialog, 2);
            assert!(!enabled());
        });
        assert!(outcome.stopped);
        let end = events.last().unwrap();
        assert_eq!(end["stop_reason"], "panic_enum_callback");
        assert_eq!(of(&events, "diag_disabled").len(), 1);
        assert!(of(&events, "watch_summary").is_empty());
        let audit = audit(&log, result.as_deref());
        assert_eq!(audit.verdict, "incomplete", "{audit:?}");
        let coverage = coverage(&log, 2);
        assert!(!coverage.ok && !coverage.summary, "{coverage:?}");
        // The dialog itself is untouched: its windows answer, and go with their subclass.
        // SAFETY: our own window.
        assert_eq!(
            unsafe { SendMessageW(d.execute, WM_GETTEXTLENGTH, 0, 0) },
            2
        );
        drop(d);
    }

    /// R2-03 B: what one generation's observation covered.
    #[test]
    fn the_coverage_of_a_watched_generation_names_its_windows() {
        let (_, log, _, result) = traced_session(|| {
            let d = Dialog::new();
            crate::diag::watch_window(d.dialog, 8);
        });
        assert_eq!(audit(&log, result.as_deref()).verdict, "complete");
        let covered = coverage(&log, 8);
        assert!(covered.ok, "{covered:?}");
        assert_eq!(covered.failed, Some(0));
        // Another generation was not observed in it.
        assert!(!coverage(&log, 9).ok);
    }
}
