//! Reading a diagnostics session back (UAT-06-B2, R2-03): what its log and its result file are
//! evidence of. Strict for this format only: a field that is missing or of another type is never
//! filled in with a value that would make the log look whole.
//!
//! Two questions, kept apart:
//!
//! - A (`audit`): is the recorded event sequence complete? `complete` only when every check below
//!   holds and the session's result file says it ended completely.
//! - B (`coverage`): did the observation cover what this diagnosis needs? For one dialog generation:
//!   every subclass attached, and the dialog, the tab control 102 and the buttons 1105 and 1106
//!   among them, with the diagnostics never stopped.
//!
//! The PO's diagnosis takes a session as evidence only when both hold.

use super::FORMAT;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// What a session is evidence of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audit {
    /// complete | lossy_but_closed | incomplete | inconsistent
    pub verdict: &'static str,
    /// Why it is not complete (fixed words), in the order found.
    pub problems: Vec<&'static str>,
    /// The session's identifier, as its first event says.
    pub session: Option<u64>,
    /// Events in the log.
    pub events: u64,
    /// Numbers from 1 to `issued` not in the log.
    pub missing: u64,
}

type Object = Map<String, Value>;

fn u64_of(object: &Object, name: &str) -> Option<u64> {
    object.get(name).and_then(Value::as_u64)
}

fn bool_of(object: &Object, name: &str) -> Option<bool> {
    object.get(name).and_then(Value::as_bool)
}

fn str_of<'a>(object: &'a Object, name: &str) -> Option<&'a str> {
    object.get(name).and_then(Value::as_str)
}

const END_COUNTS: [&str; 8] = [
    "session",
    "issued",
    "written",
    "queue_full",
    "over_cap",
    "write_failed",
    "flush_failed",
    "after_close",
];
const END_FLAGS: [&str; 4] = ["inflight_timeout", "capped", "stopped", "lossless"];
/// The stop reasons the diagnostics write (`guarded`, `enum_step`); "none" while not stopped.
const STOP_REASONS: [&str; 2] = ["panic_recording", "panic_enum_callback"];

/// Whether a stop state is one the diagnostics write (R3-01): not stopped with "none", or stopped
/// with one of their reasons. Nothing else is taken for either.
fn stop_state_ok(stopped: bool, reason: &str) -> bool {
    if stopped {
        STOP_REASONS.contains(&reason)
    } else {
        reason == "none"
    }
}

/// Reads a session: its log (`log`) and its result file (`result`, `None` when there is none).
///
/// `inconsistent`: the log contradicts itself or its result (a line that is no JSON object, cut
/// off or of unknown shape; a missing or mistyped field; no single first event or end record; an
/// event after the end; a number twice or out of order within its thread; counts that do not add
/// up; a `lossless` that the counts deny; a cap or a stop the counts deny; a result of another
/// session). `incomplete`: nothing contradicts, but the end is not proven (no end record, no
/// result, an end that was not `complete`, hand-overs not drained, the diagnostics stopped).
/// `lossy_but_closed`: ended completely with every lost event counted (queue full, cap).
/// `complete`: ended completely, nothing lost.
pub fn audit(log: &str, result: Option<&str>) -> Audit {
    let mut wrong: Vec<&'static str> = Vec::new();
    let mut unproven: Vec<&'static str> = Vec::new();
    fn note(list: &mut Vec<&'static str>, word: &'static str) {
        if !list.contains(&word) {
            list.push(word);
        }
    }

    let mut lines: Vec<&str> = log.split('\n').collect();
    // Every line ends with a line end: anything after the last one is a line cut off.
    if lines.last() == Some(&"") {
        lines.pop();
    } else if !log.is_empty() {
        note(&mut wrong, "partial_line");
    }

    let mut start: Option<(usize, Object)> = None;
    let mut starts = 0;
    let mut end: Option<(usize, Object)> = None;
    let mut ends = 0;
    let mut capped_note = false;
    let mut disabled_event = false;
    let mut seqs: Vec<u64> = Vec::new();
    let mut last_in_thread: HashMap<u64, u64> = HashMap::new();
    let mut last_line = 0;

    for (at, line) in lines.iter().enumerate() {
        last_line = at;
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            note(&mut wrong, "bad_json");
            continue;
        };
        if object.get("writer").is_some() {
            if object.get("writer") != Some(&Value::Bool(true)) {
                note(&mut wrong, "bad_writer_record");
                continue;
            }
            match str_of(&object, "kind") {
                Some("session_end") => {
                    ends += 1;
                    end = Some((at, object));
                }
                Some("log_cap_reached") => {
                    if u64_of(&object, "cap_bytes").is_none()
                        || u64_of(&object, "first_lost_seq").is_none()
                    {
                        note(&mut wrong, "bad_writer_record");
                    }
                    capped_note = true;
                }
                _ => note(&mut wrong, "bad_writer_record"),
            }
            continue;
        }
        let (Some(seq), Some(_), Some(thread), Some(_), Some(kind)) = (
            u64_of(&object, "seq"),
            u64_of(&object, "t_us"),
            u64_of(&object, "thread"),
            u64_of(&object, "gen"),
            str_of(&object, "kind"),
        ) else {
            note(&mut wrong, "event_field");
            continue;
        };
        if seq == 0 {
            note(&mut wrong, "event_field");
            continue;
        }
        if end.is_some() {
            note(&mut wrong, "event_after_end");
        }
        // Numbers are given right before the hand-over: within one thread they only grow.
        if let Some(last) = last_in_thread.insert(thread, seq) {
            if seq <= last {
                note(&mut wrong, "thread_order");
            }
        }
        seqs.push(seq);
        match kind {
            "session_start" => {
                starts += 1;
                start = Some((at, object));
            }
            "diag_disabled" => disabled_event = true,
            _ => {}
        }
    }

    let events = seqs.len() as u64;
    let distinct: HashSet<u64> = seqs.iter().copied().collect();
    if distinct.len() != seqs.len() {
        note(&mut wrong, "duplicate_seq");
    }

    // The first event: exactly one, number 1, every field of its type.
    let mut session = None;
    match (&start, starts) {
        (Some((_, object)), 1) => {
            let fields_ok = u64_of(object, "format") == Some(FORMAT)
                && u64_of(object, "pid").is_some()
                && u64_of(object, "queue_cap").is_some()
                && u64_of(object, "file_cap").is_some()
                && str_of(object, "version").is_some();
            session = u64_of(object, "session");
            if !fields_ok || session.is_none() {
                note(&mut wrong, "start_field");
            }
            // R3-02: number 1 and the log's first record (no event of any thread before it).
            if u64_of(object, "seq") != Some(1) || start.as_ref().is_some_and(|(at, _)| *at != 0) {
                note(&mut wrong, "start_not_first");
            }
        }
        (_, 0) => note(&mut wrong, "no_start"),
        _ => note(&mut wrong, "start_count"),
    }

    // The end record: exactly one, the last line, every field of its type, counts adding up.
    let mut missing = 0;
    let mut lossless = false;
    let mut stopped_in_log = false;
    let mut end_stop: Option<(bool, String)> = None;
    match (&end, ends) {
        (None, _) => note(&mut unproven, "no_end"),
        (Some(_), n) if n > 1 => note(&mut wrong, "end_count"),
        (Some((at, object)), _) => {
            if *at != last_line {
                note(&mut wrong, "event_after_end");
            }
            let counts: Option<Vec<u64>> = END_COUNTS.iter().map(|k| u64_of(object, k)).collect();
            let flags: Option<Vec<bool>> = END_FLAGS.iter().map(|k| bool_of(object, k)).collect();
            match (counts, flags, str_of(object, "stop_reason")) {
                (Some(c), Some(f), Some(reason)) => {
                    let [end_session, issued, written, queue_full, over_cap, write_failed, flush_failed, _] =
                        c[..]
                    else {
                        unreachable!()
                    };
                    let [inflight_timeout, capped, stopped, said_lossless] = f[..] else {
                        unreachable!()
                    };
                    stopped_in_log = stopped;
                    end_stop = Some((stopped, reason.to_owned()));
                    if session.is_some() && session != Some(end_session) {
                        note(&mut wrong, "session_mismatch");
                    }
                    if seqs.iter().any(|s| *s > issued) {
                        note(&mut wrong, "seq_beyond_issued");
                    }
                    if written != events {
                        note(&mut wrong, "written_mismatch");
                    }
                    let present = distinct.iter().filter(|s| **s <= issued).count() as u64;
                    missing = issued.saturating_sub(present);
                    // R3-02: counts out of range are a contradiction, never a wrapped sum.
                    let counted = queue_full
                        .checked_add(over_cap)
                        .and_then(|sum| sum.checked_add(write_failed));
                    match counted {
                        None => note(&mut wrong, "count_overflow"),
                        Some(counted) if counted != missing => note(&mut wrong, "unexplained_gap"),
                        Some(_) => {}
                    }
                    let should = written == issued
                        && counted == Some(0)
                        && flush_failed == 0
                        && !inflight_timeout
                        && !stopped
                        && !capped;
                    if said_lossless != should {
                        note(&mut wrong, "lossless_contradiction");
                    }
                    if capped != capped_note || (capped && over_cap == 0) {
                        note(&mut wrong, "cap_contradiction");
                    }
                    if !stop_state_ok(stopped, reason) || (disabled_event && !stopped) {
                        note(&mut wrong, "stop_contradiction");
                    }
                    if flush_failed > 0 {
                        note(&mut unproven, "flush_failed");
                    }
                    if inflight_timeout {
                        note(&mut unproven, "not_drained");
                    }
                    if stopped {
                        note(&mut unproven, "stopped");
                    }
                    lossless = said_lossless;
                }
                _ => note(&mut wrong, "end_field"),
            }
        }
    }
    if disabled_event {
        note(&mut unproven, "stopped");
    }

    // The result file: the end as the process saw it, of this session.
    match result {
        None => note(&mut unproven, "no_result"),
        Some(text) => {
            let parsed = text
                .strip_suffix('\n')
                .and_then(|line| serde_json::from_str::<Value>(line).ok());
            match parsed {
                Some(Value::Object(object))
                    if object.get("writer") == Some(&Value::Bool(true))
                        && str_of(&object, "kind") == Some("session_result") =>
                {
                    match (
                        u64_of(&object, "format"),
                        u64_of(&object, "session"),
                        str_of(&object, "end"),
                        bool_of(&object, "drained"),
                        bool_of(&object, "stopped"),
                        str_of(&object, "stop_reason"),
                    ) {
                        (
                            Some(FORMAT),
                            Some(result_session),
                            Some(word),
                            Some(drained),
                            Some(stopped),
                            Some(reason),
                        ) => {
                            // R3-01: the result's stop state is one the diagnostics write, and the
                            // same as its end record's.
                            if !stop_state_ok(stopped, reason) {
                                note(&mut wrong, "result_stop_contradiction");
                            }
                            if let Some((end_stopped, end_reason)) = &end_stop {
                                if *end_stopped != stopped || end_reason != reason {
                                    note(&mut wrong, "stop_mismatch");
                                }
                            }
                            if session.is_some() && session != Some(result_session) {
                                note(&mut wrong, "result_session_mismatch");
                            }
                            if word != "complete" {
                                note(&mut unproven, "end_not_complete");
                            }
                            if !drained {
                                note(&mut unproven, "not_drained");
                            }
                            if stopped || stopped_in_log {
                                note(&mut unproven, "stopped");
                            }
                        }
                        _ => note(&mut unproven, "result_field"),
                    }
                }
                _ => note(&mut unproven, "bad_result"),
            }
        }
    }

    let verdict = if !wrong.is_empty() {
        "inconsistent"
    } else if !unproven.is_empty() {
        "incomplete"
    } else if lossless {
        "complete"
    } else {
        "lossy_but_closed"
    };
    wrong.extend(unproven);
    Audit {
        verdict,
        problems: wrong,
        session,
        events,
        missing,
    }
}

/// What the observation of one dialog generation covered (B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub gen: u64,
    /// Its `watch_summary` is in the log.
    pub summary: bool,
    /// Subclasses that could not be attached (`watch_summary.failed`; unknown without a summary).
    pub failed: Option<u64>,
    /// Watched successfully: the dialog (0), the tab control (102), 1105 and 1106.
    pub dialog: bool,
    pub tab: bool,
    pub execute: bool,
    pub back: bool,
    /// The diagnostics never stopped in the session.
    pub never_stopped: bool,
    /// All of the above.
    pub ok: bool,
}

/// What the observation of generation `gen` covered in `log` (B; see the module notes).
pub fn coverage(log: &str, gen: u64) -> Coverage {
    let mut summary = None;
    let mut watched: HashSet<i64> = HashSet::new();
    let mut never_stopped = true;
    for line in log.lines() {
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if str_of(&object, "kind") == Some("diag_disabled")
            || (object.get("writer") == Some(&Value::Bool(true))
                && bool_of(&object, "stopped") == Some(true))
        {
            never_stopped = false;
        }
        if u64_of(&object, "gen") != Some(gen) {
            continue;
        }
        match str_of(&object, "kind") {
            Some("watch_summary") => {
                summary = Some(u64_of(&object, "failed"));
            }
            Some("control_watch") if bool_of(&object, "ok") == Some(true) => {
                if let Some(ctrl) = object.get("ctrl").and_then(Value::as_i64) {
                    watched.insert(ctrl);
                }
            }
            _ => {}
        }
    }
    let failed = summary.flatten();
    let (dialog, tab, execute, back) = (
        watched.contains(&0),
        watched.contains(&102),
        watched.contains(&1105),
        watched.contains(&1106),
    );
    Coverage {
        gen,
        summary: summary.is_some(),
        failed,
        dialog,
        tab,
        execute,
        back,
        never_stopped,
        ok: failed == Some(0) && dialog && tab && execute && back && never_stopped,
    }
}
