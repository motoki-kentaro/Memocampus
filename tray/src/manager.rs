//! The MCP instances the tray manages (Issue #105, Slice 2B): one `Supervisor` (Issue #67, Slice 1,
//! unchanged in what it does) per configured instance, keyed by the instance id.
//!
//! What the manager does: it keeps the instances of the last valid settings, creates and retires
//! their supervisors, sends each the operations asked for it, collects their state reports and
//! tells which settings each one was started with. It never waits: every supervisor runs on its own
//! thread, and a command is a message to it, so one instance stopping, backing off or hanging holds
//! up no other and no menu. It holds no lock while anything is waited for.
//!
//! What it never does: write the settings, an approval or a token; read the approvals; start an
//! instance whose target changed or that was removed; start anything while the settings file is
//! not usable; stop a process it did not start (a supervisor only ever ends its own child, through
//! its handle).
//!
//! Identity. An instance is its id: the order of the settings, the name and the port are not. Every
//! supervisor gets an incarnation number when it is created, carried by each of its reports; a report
//! from a supervisor that has been replaced (the instance was removed and named again) is ignored, so
//! it can never overwrite the state of the new one. (This is a process-management number, unrelated
//! to the approval generation of Slice 2A.)
//!
//! Settings changes, for an instance that keeps its id:
//! - name, description, port, Host names: kept as the saved settings; a running server keeps what it
//!   was started with until the user restarts it ("restart needed" is shown). Nothing restarts by
//!   itself.
//! - `server_autostart`: read only when the tray starts; never starts or stops anything at a reload.
//! - the target vault: **held**. Editing the file revokes no approval (Slice 2A), and approves none,
//!   so the change is not taken as done: the tray's server of that instance is stopped, and the
//!   instance is not started again (by a click, Start All, a restart or a crash restart) until the
//!   target is back to the one this tray session knew it by. Confirming a new target is an approval
//!   operation of the Native Host (Slice 2C). After the tray restarts, the hold is gone, and what
//!   stands between the new target and any client is the approval itself: `memocampus-mcp` refuses
//!   a target its instance is not approved for (`vault_publication_pending`), at every start.
//! - removed from the file: its supervisor stops its server and ends; the instance stays listed as
//!   removed, with its approval and token **not** revoked (only the Native Host's `forget_instance`
//!   does that, Slice 2C). Named again in this session it gets a new supervisor, held if its target
//!   is not the one first known.
//!
//! A new instance in the file gets a supervisor and is not started (not even with `server_autostart`:
//! that is read at the tray's start); without an approval the server refuses it when it is started.
//!
//! A file that cannot be used (invalid, version 1, unknown version) changes no instance: what runs
//! keeps running (its settings were valid and its server checks its approval itself), and nothing
//! is started or restarted, not even after a crash, until a valid file is loaded.
//!
//! Concurrency (Slice 2B, review round 1). Everything a start depends on is on one **board**, behind
//! one lock: for every supervisor (by incarnation) its instance's saved settings, its hold, whether
//! it is retired, the supervisors of the same instance it must wait for, and what it last started
//! with; and, for all, settings usability, deletion intents by instance ID and quitting.
//!
//! - The manager changes the board only in single critical sections (`write_board`): a reload is
//!   decided first and written at once, so a supervisor never sees a target without its hold, nor
//!   a file made usable before every instance has its new settings.
//! - A supervisor asks the board twice per start (`supervisor::LaunchSource`): before creating the
//!   process, and after creating it suspended and before letting it run (the commit). A change that
//!   withdraws the right to start (a hold, a removal, an unusable file, the quit) bumps the slot's
//!   epoch, so a start prepared before it is never committed after it: its child is ended without
//!   having run. Deletion reservations are checked under the Board lock at both steps and persist
//!   for this Tray run. The commit and the child's resume share that lock.
//! - Lock order: the board lock is the only lock the manager and the sources take, and nothing is
//!   waited for under it (no process is created or stopped, no supervisor is spawned or joined,
//!   no command is sent while it is held). The supervisor takes its command lock before the
//!   Board lock at commit. A supervisor's snapshot lock is never taken under the Board lock.
//! - A removed instance's supervisor is retired for good: its slot stays retired (a new
//!   incarnation gets a new slot), it is asked to quit (irreversible), and an instance named again
//!   gets a new supervisor that starts nothing until every earlier supervisor of that id has ended
//!   and seen its child exit (`supervisor::Tracker`). The new supervisor is made at once and waits
//!   in that state, rather than being made later: the menu keeps one entry per id, the refusal is
//!   decided under the same lock as every other, and nothing needs to be scheduled.
//!
//! What runs (Slice 2C-3, review round 1). A commit issues the start's `LaunchId` (the slot's
//! incarnation and a number counted per slot) and records it with what the start was given; the
//! supervisor carries that id on its reports from the resume on. `statuses` tells, under the same
//! lock, whether the start the latest report names is the one recorded (`applied_settings`): only
//! then are the applied settings, "restart needed" and "hosts changed" known. A report of an earlier
//! start, a start in progress or one stopping are "not confirmed"; a server that does not run has
//! nothing applied. The commit boundary and the lock order are unchanged: the id is issued inside
//! the commit's existing critical section.

use crate::admin::CancelToken;
use crate::deletions::{self, Pending, RecordOutcome, Update};
use crate::settings::{is_instance_id, same_target, Instance, SaveOutcome, Settings};
use crate::state::{DeletionBlock, ErrorKind, LaunchId, ServerState, Snapshot};
use crate::supervisor::{
    Command, Discard, Finish, LaunchSource, LaunchSpec, Prepared, SpecSource, StopReceipt,
    Supervisor, Timings, Tracker,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const SUPERVISORS_WAIT: Duration = Duration::from_secs(15);

/// Which supervisor of an instance a report comes from.
pub type Incarnation = u64;

/// Why an instance may not be started now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Its target in the settings is not the one this session first knew it by.
    TargetChanged,
    /// It is no longer in the settings.
    Removed,
}

impl Hold {
    pub fn code(self) -> &'static str {
        match self {
            Self::TargetChanged => "instance_target_changed",
            Self::Removed => "instance_removed",
        }
    }
}

/// Why an operation on an instance was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    UnknownInstance,
    Held(Hold),
    DeletionBlocked(DeletionBlock),
    RegeneratingToken,
    SettingsUnusable,
    Quitting,
    /// A restart of a server that does not run (it would be a start in disguise).
    NotRunning,
    /// The supervisor of the instance's earlier form has not ended yet.
    PreviousNotEnded,
}

/// Makes the supervisor of one instance. The product makes one with the real launcher and an
/// observer that reports `(id, incarnation, snapshot)` to the UI; the tests make fakes.
pub trait Spawner {
    fn spawn(&mut self, id: &str, incarnation: Incarnation, source: SpecSource) -> Supervisor;
}

/// What one supervisor may start.
#[derive(Debug, Clone)]
struct Slot {
    /// The saved settings of the instance: what a start uses.
    instance: Instance,
    hold: Option<Hold>,
    /// Its instance was removed: this supervisor never starts anything again.
    retired: bool,
    /// Bumped whenever the right to start is withdrawn: a start prepared under an older epoch is
    /// not committed.
    epoch: u64,
    /// What its last committed start was given, with that start's id (Slice 2C-3, review round 1):
    /// it says what runs only for the start a report names (`applied_settings`).
    applied: Option<(LaunchId, Instance)>,
    /// How many starts this slot (this incarnation) has committed: the last `LaunchId::number`.
    launches: u64,
    /// Earlier supervisors of the same instance that must have ended (with their children) first.
    predecessors: Vec<Arc<Tracker>>,
}

impl Slot {
    fn waits_for_previous(&self) -> bool {
        self.predecessors.iter().any(|p| !p.settled())
    }

    fn previous(&self) -> Previous {
        if self.predecessors.iter().any(|p| p.lost_a_child()) {
            Previous::Unconfirmed
        } else if self.waits_for_previous() {
            Previous::Stopping
        } else {
            Previous::Ended
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Board {
    /// The code of a settings file that cannot be used.
    unusable: Option<String>,
    quitting: bool,
    deletions_unavailable: bool,
    /// Confirmed on disk. The lifetime of these IDs is independent of the slots.
    deletions: Pending,
    /// In flight, or a failed add still blocked for this Tray run.
    recording: Pending,
    /// Completed deletions still block same-session ID reuse.
    deleted: Pending,
    orphan_recovering: Pending,
    regenerating: HashMap<String, RegenerationGate>,
    slots: HashMap<Incarnation, Slot>,
}

#[derive(Debug, Clone)]
enum RegenerationGate {
    Active {
        restart: bool,
    },
    AwaitingExit {
        incarnation: Incarnation,
        trackers: Vec<Arc<Tracker>>,
    },
    Recovered,
}

impl RegenerationGate {
    fn blocks_start(&self) -> bool {
        !matches!(self, Self::Recovered)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegenerationStatus {
    Running,
    AwaitingExit,
    Recovered,
}

impl Board {
    fn deletion_block(&self, id: &str) -> Option<DeletionBlock> {
        if self.deletions_unavailable {
            Some(DeletionBlock::Unavailable)
        } else if self.deletions.contains(id)
            || self.recording.contains(id)
            || self.deleted.contains(id)
        {
            Some(DeletionBlock::Pending)
        } else {
            None
        }
    }

    fn check_deletion(&self, slot: &Slot) -> Result<(), Discard> {
        match self.deletion_block(&slot.instance.id) {
            Some(reason) => Err(Discard::Refused(ErrorKind::DeletionBlocked(reason))),
            None => Ok(()),
        }
    }

    /// Whether the supervisor `incarnation` may start now, and from which slot.
    fn verdict(&self, incarnation: Incarnation) -> Result<&Slot, Discard> {
        let removed = || Discard::Refused(ErrorKind::Held(Hold::Removed.code().into()));
        let slot = self.slots.get(&incarnation).ok_or_else(removed)?;
        if self.quitting {
            return Err(Discard::Superseded);
        }
        if slot.retired {
            return Err(removed());
        }
        if self
            .regenerating
            .get(&slot.instance.id)
            .is_some_and(RegenerationGate::blocks_start)
        {
            return Err(Discard::Superseded);
        }
        if let Some(code) = &self.unusable {
            return Err(Discard::Refused(ErrorKind::SettingsInvalid(code.clone())));
        }
        if let Some(hold) = slot.hold {
            return Err(Discard::Refused(ErrorKind::Held(hold.code().into())));
        }
        if slot.waits_for_previous() {
            return Err(Discard::Refused(ErrorKind::PreviousNotEnded));
        }
        Ok(slot)
    }

    fn revoke_all(&mut self) {
        for slot in self.slots.values_mut() {
            slot.epoch += 1;
        }
    }
}

type SharedBoard = Arc<Mutex<Board>>;

fn lock(board: &SharedBoard) -> MutexGuard<'_, Board> {
    board.lock().unwrap_or_else(|e| e.into_inner())
}

/// Shared with the operations thread for 2C-6D. Record before any deletion side effects.
#[derive(Clone)]
pub struct DeletionGate {
    board: SharedBoard,
    app_dir: PathBuf,
}

pub(crate) struct OrphanRecoveryTarget {
    gate: DeletionGate,
    id: String,
    trackers: Vec<Arc<Tracker>>,
}

impl OrphanRecoveryTarget {
    pub(crate) fn matches(&self, id: &str) -> bool {
        let board = lock(&self.gate.board);
        id == self.id
            && !board.quitting
            && board.unusable.is_none()
            && !board.deletions_unavailable
            && board.deletions.contains(id)
            && board.orphan_recovering.contains(id)
    }

    pub(crate) fn exit_confirmed(&self) -> bool {
        self.trackers.iter().all(|tracker| tracker.settled())
    }

    pub(crate) fn clear(&self) -> RecordOutcome {
        self.gate.clear_completed(&self.id)
    }
}

impl Drop for OrphanRecoveryTarget {
    fn drop(&mut self) {
        lock(&self.gate.board).orphan_recovering.remove(&self.id);
    }
}

impl DeletionGate {
    pub(crate) fn token_allowed(&self, id: &str) -> bool {
        self.token_block(id).is_none()
    }

    pub(crate) fn token_block(&self, id: &str) -> Option<DeletionBlock> {
        let board = lock(&self.board);
        if board.quitting {
            Some(DeletionBlock::Unavailable)
        } else {
            board.deletion_block(id)
        }
    }

    pub(crate) fn record(&self, app_dir: &Path, id: &str) -> RecordOutcome {
        if app_dir != self.app_dir {
            return RecordOutcome::Unavailable;
        }
        self.record_with(id, |required| deletions::add(app_dir, id, required))
    }

    fn record_with(&self, id: &str, persist: impl FnOnce(&Pending) -> Update) -> RecordOutcome {
        if !is_instance_id(id) {
            return RecordOutcome::InvalidId;
        }
        let required = {
            let mut board = lock(&self.board);
            if board.quitting {
                return RecordOutcome::Quitting;
            }
            if board.deletions_unavailable {
                return RecordOutcome::Unavailable;
            }
            board.recording.insert(id.into());
            board.deletions.clone()
        };
        // The target is gated before any disk I/O. No Board lock is held during persistence.
        let update = persist(&required);
        let mut board = lock(&self.board);
        if let Some(observed) = update.observed {
            board.deletions.extend(observed);
        }
        match update.outcome {
            RecordOutcome::Recorded => {
                board.recording.remove(id);
            }
            RecordOutcome::Unavailable | RecordOutcome::Unknown => {
                board.deletions_unavailable = true;
            }
            _ => {}
        }
        // A confirmed failure or contention leaves the target blocked and allows a retry.
        // Unknown/unavailable latches the global gate until a new Tray reads disk at startup.
        match update.outcome {
            RecordOutcome::Recorded if board.quitting => RecordOutcome::Quitting,
            RecordOutcome::Recorded if board.deletions_unavailable => RecordOutcome::Unavailable,
            outcome => outcome,
        }
    }

    /// Only the serialized Controller calls this after the confirmed settings save.
    pub(crate) fn clear_completed(&self, id: &str) -> RecordOutcome {
        let required = {
            let board = lock(&self.board);
            if board.quitting {
                return RecordOutcome::Quitting;
            }
            if board.deletions_unavailable || !board.deletions.contains(id) {
                return RecordOutcome::Unavailable;
            }
            board.deletions.clone()
        };
        let update = deletions::clear(&self.app_dir, id, &required);
        let mut board = lock(&self.board);
        if let Some(observed) = update.observed {
            board.deletions.extend(observed);
        }
        match update.outcome {
            RecordOutcome::Recorded => {
                board.deleted.insert(id.to_owned());
                board.deletions.remove(id);
            }
            RecordOutcome::Unknown | RecordOutcome::Unavailable => {
                board.deletions_unavailable = true;
            }
            _ => {}
        }
        update.outcome
    }

    pub(crate) fn orphan_ids(&self, saved_ids: &Pending) -> Vec<String> {
        let board = lock(&self.board);
        if board.quitting || board.deletions_unavailable || board.unusable.is_some() {
            return Vec::new();
        }
        board.deletions.difference(saved_ids).cloned().collect()
    }

    pub(crate) fn begin_orphan_recovery(
        &self,
        id: &str,
        saved_ids: &Pending,
        trackers: Vec<Arc<Tracker>>,
    ) -> Option<OrphanRecoveryTarget> {
        if !is_instance_id(id) || saved_ids.contains(id) {
            return None;
        }
        let mut board = lock(&self.board);
        if board.quitting
            || board.unusable.is_some()
            || board.deletions_unavailable
            || !board.deletions.contains(id)
            || board.orphan_recovering.contains(id)
            || board
                .regenerating
                .get(id)
                .is_some_and(RegenerationGate::blocks_start)
        {
            return None;
        }
        board.orphan_recovering.insert(id.to_owned());
        Some(OrphanRecoveryTarget {
            gate: self.clone(),
            id: id.to_owned(),
            trackers,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionStopError {
    Unconfirmed,
    TimedOut,
    Cancelled,
}

/// The exact saved instance and its process owners when the UI accepted confirmation.
pub(crate) struct DeletionTarget {
    pub gate: DeletionGate,
    id: String,
    incarnation: Incarnation,
    stop: Option<StopReceipt>,
    current: Arc<Tracker>,
    predecessors: Vec<Arc<Tracker>>,
}

impl DeletionTarget {
    pub(crate) fn matches(&self, id: &str, saved_target: &str) -> bool {
        let board = lock(&self.gate.board);
        id == self.id
            && !board.quitting
            && board.unusable.is_none()
            && board.slots.get(&self.incarnation).is_some_and(|slot| {
                !slot.retired && slot.instance.id == id && slot.instance.vault_path == saved_target
            })
    }

    pub(crate) fn stop_and_confirm(
        &mut self,
        cancel: &CancelToken,
    ) -> Result<(), DeletionStopError> {
        self.stop_confirmed(cancel).map(|_| ())
    }

    fn stop_confirmed(&mut self, cancel: &CancelToken) -> Result<bool, DeletionStopError> {
        use std::sync::mpsc::RecvTimeoutError;
        let deadline = Instant::now() + SUPERVISORS_WAIT;
        let poll = Timings::standard().poll;
        if cancel.is_cancelled() {
            return Err(DeletionStopError::Cancelled);
        }
        let reply = self
            .stop
            .take()
            .ok_or(DeletionStopError::Unconfirmed)?
            .request();
        let mut current_stopped = None;
        loop {
            if cancel.is_cancelled() {
                return Err(DeletionStopError::Cancelled);
            }
            if self
                .predecessors
                .iter()
                .any(|tracker| tracker.lost_a_child())
            {
                return Err(DeletionStopError::Unconfirmed);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DeletionStopError::TimedOut);
            }
            let wait = poll.min(remaining);
            if let Some(was_running) = current_stopped {
                if self.predecessors.iter().all(|tracker| tracker.settled()) {
                    return Ok(was_running);
                }
                std::thread::sleep(wait);
            } else {
                match reply.recv_timeout(wait) {
                    Ok(reply) if reply.confirmed => current_stopped = Some(reply.was_running),
                    Ok(_) | Err(RecvTimeoutError::Disconnected) => {
                        return Err(DeletionStopError::Unconfirmed);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }
}

pub(crate) struct RegenerationTarget {
    target: DeletionTarget,
    release: bool,
}

impl RegenerationTarget {
    pub(crate) fn matches(&self, id: &str, vault: &str) -> bool {
        self.target.matches(id, vault) && self.target.gate.token_allowed(id)
    }

    pub(crate) fn stop(&mut self, cancel: &CancelToken) -> Result<bool, DeletionStopError> {
        self.release = false;
        let running = self.target.stop_confirmed(cancel)?;
        self.release = true;
        Ok(running)
    }

    pub(crate) fn restart_permitted(&self) -> bool {
        lock(&self.target.gate.board)
            .regenerating
            .get(&self.target.id)
            .is_some_and(|gate| matches!(gate, RegenerationGate::Active { restart: true }))
    }
}

impl Drop for RegenerationTarget {
    fn drop(&mut self) {
        let mut board = lock(&self.target.gate.board);
        if self.release {
            board.regenerating.remove(&self.target.id);
        } else if !board.quitting {
            let mut trackers = Vec::with_capacity(1 + self.target.predecessors.len());
            trackers.push(Arc::clone(&self.target.current));
            trackers.extend(self.target.predecessors.iter().cloned());
            board.regenerating.insert(
                self.target.id.clone(),
                RegenerationGate::AwaitingExit {
                    incarnation: self.target.incarnation,
                    trackers,
                },
            );
        }
    }
}

/// The source of one supervisor: its slot on the board.
struct BoardSource {
    board: SharedBoard,
    incarnation: Incarnation,
    /// The epoch and settings of the start being prepared.
    prepared: Option<(u64, Instance)>,
}

impl LaunchSource for BoardSource {
    fn prepare(&mut self) -> Result<Prepared, Discard> {
        let board = lock(&self.board);
        let slot = board.verdict(self.incarnation)?;
        board.check_deletion(slot)?;
        self.prepared = Some((slot.epoch, slot.instance.clone()));
        Ok(Prepared {
            spec: LaunchSpec {
                args: slot.instance.server_args(),
            },
            ticket: slot.epoch,
        })
    }

    /// The commit boundary (unchanged), and the start's id: issued here, under the same lock, and
    /// recorded with what the start was given. A number is never used twice within an incarnation:
    /// past the last one the start is refused, never wrapped.
    fn commit(
        &mut self,
        ticket: u64,
        resume: &mut dyn FnMut() -> Result<(), Discard>,
    ) -> Result<LaunchId, Discard> {
        let mut board = lock(&self.board);
        let prepared = self.prepared.take();
        let slot = board.verdict(self.incarnation)?;
        board.check_deletion(slot)?;
        let epoch = slot.epoch;
        let Some((_, instance)) = prepared.filter(|(at, _)| *at == ticket && epoch == ticket)
        else {
            return Err(Discard::Superseded);
        };
        let Some(slot) = board.slots.get_mut(&self.incarnation) else {
            return Err(Discard::Superseded);
        };
        let Some(number) = slot.launches.checked_add(1) else {
            return Err(Discard::Refused(ErrorKind::LaunchFailed));
        };
        slot.launches = number;
        let launch = LaunchId {
            incarnation: self.incarnation,
            number,
        };
        slot.applied = Some((launch, instance));
        // Linearize the actual resume against an intent reservation, under the Board lock.
        resume()?;
        Ok(launch)
    }
}

struct Entry {
    saved: Instance,
    /// The target this session first knew the instance by: the only one it may start with.
    baseline_target: String,
    hold: Option<Hold>,
    /// It is no longer in the settings (its supervisor is retiring or gone).
    removed: bool,
    snapshot: Snapshot,
    incarnation: Incarnation,
    supervisor: Option<Supervisor>,
}

/// The supervisor of a removed instance, asked to quit and stopping its server on its own.
struct Retiring {
    id: String,
    supervisor: Supervisor,
    tracker: Arc<Tracker>,
}

/// One instance as the view needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub id: String,
    pub saved: Instance,
    pub snapshot: Snapshot,
    pub hold: Option<Hold>,
    pub deletion_block: Option<DeletionBlock>,
    pub regeneration: Option<RegenerationStatus>,
    /// What its running server was started with, as far as it is known (Slice 2C-3, review round
    /// 1): decided under the board's lock, from the start the supervisor's report names.
    pub applied: AppliedSettings,
    /// Its running server was started with server settings that differ from the saved ones (known:
    /// `applied` is confirmed; never decided from another start's record).
    pub restart_needed: bool,
    /// Its running server was started with other allowed Host names than the saved ones: the ones
    /// it was started with are still the ones in effect (known, as above).
    pub hosts_changed: bool,
    /// The supervisor of its earlier form (before it was removed) and that one's server.
    pub previous: Previous,
    pub incarnation: Incarnation,
}

/// What an instance's running server was started with, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppliedSettings {
    /// No server runs (stopped, in error): nothing is applied.
    NotRunning,
    /// A server starts or stops, or the start reported running is not the one recorded (a report
    /// of an earlier start not yet replaced by the newer one's): not known now. Never "the same as
    /// saved", never "different".
    Unconfirmed,
    /// The start the supervisor reports running is the one the board recorded: what it was given.
    Confirmed(Instance),
}

/// What runs, from a supervisor's report and the board's record of its last committed start: the
/// record counts only for the very start the report names (incarnation and number), and only while
/// that start is reported running.
pub fn applied_settings(
    snapshot: &Snapshot,
    record: Option<&(LaunchId, Instance)>,
) -> AppliedSettings {
    match snapshot.state {
        ServerState::Running => match (snapshot.launch, record) {
            (Some(reported), Some((recorded, settings))) if reported == *recorded => {
                AppliedSettings::Confirmed(settings.clone())
            }
            _ => AppliedSettings::Unconfirmed,
        },
        ServerState::Starting | ServerState::Stopping => AppliedSettings::Unconfirmed,
        ServerState::Stopped | ServerState::Error(_) => AppliedSettings::NotRunning,
    }
}

/// Whether a save result that comes after this UI took it as not known may, by itself, lift the
/// restriction made for it (review round 2, R2-F1): never.
///
/// - `Saved`: the file holds what was written; that is a new reading of the operations thread and
///   is applied as one (`take_reading`), never by this.
/// - `Failed`: made either before the file was read at all (the temporary file could not be
///   written) or after a rename that failed and a reading equal to the basis: the two are not told
///   apart, so it proves nothing of what the file holds now.
/// - `Refused`: the rules refused the settings before the file was read.
/// - every `Conflict`: the file is not the basis (changed, removed, made, unusable, unreadable).
/// - `Unknown`: not known.
///
/// Nothing was written by the save in all but `Saved`, but "not written by us" does not make the
/// settings the manager had the file's: they may be another program's old version.
pub fn late_result_lifts(outcome: &SaveOutcome) -> bool {
    match outcome {
        SaveOutcome::Saved => false,
        SaveOutcome::Failed
        | SaveOutcome::Refused(_)
        | SaveOutcome::Conflict(_)
        | SaveOutcome::Unknown => false,
    }
}

/// Whether an instance named again after its removal still waits for its earlier supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Previous {
    /// Nothing to wait for.
    Ended,
    /// The earlier supervisor is still stopping its server: nothing is started until it has.
    Stopping,
    /// The earlier supervisor could not confirm that its server ended: nothing is started in this
    /// tray session (its job object ends that server when the tray exits).
    Unconfirmed,
}

/// What a reload did to the instances, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Updated(String),
    TargetHeld(String),
    TargetRestored(String),
    Removed(String),
    Readded(String),
}

/// The allowed Host names as a set: compared without regard to case or order (as they are matched).
fn host_set(hosts: &[String]) -> Vec<String> {
    let mut set: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
    set.sort();
    set.dedup();
    set
}

fn hosts_differ(a: &Instance, b: &Instance) -> bool {
    host_set(&a.allow_hosts) != host_set(&b.allow_hosts)
}

/// The fields `memocampus-mcp` reads at its start: a difference needs a restart to take effect.
fn server_fields_differ(a: &Instance, b: &Instance) -> bool {
    a.name != b.name
        || a.description != b.description
        || !same_target(&a.vault_path, &b.vault_path)
        || a.listen_port != b.listen_port
        || hosts_differ(a, b)
}

fn is_live(state: &ServerState) -> bool {
    matches!(state, ServerState::Running | ServerState::Starting)
}

#[cfg(test)]
type BoardHook = Box<dyn FnMut(&Board) + Send>;

pub struct InstanceManager {
    spawner: Box<dyn Spawner>,
    /// In the order of the settings; removed instances after them.
    entries: Vec<Entry>,
    next_incarnation: Incarnation,
    retiring: Vec<Retiring>,
    board: SharedBoard,
    app_dir: PathBuf,
    /// A valid settings file has been applied at least once.
    loaded: bool,
    quitting: bool,
    /// Bumped whenever the menu needs other items (instances added, removed, renamed, reordered).
    layout: u64,
    /// Tests: sees the board at the end of every critical section the manager writes in.
    #[cfg(test)]
    hook: Option<BoardHook>,
}

impl InstanceManager {
    pub fn new(spawner: Box<dyn Spawner>, app_dir: &Path) -> Self {
        let mut board = Board::default();
        match deletions::read(app_dir) {
            Ok(pending) => board.deletions = pending.unwrap_or_default(),
            Err(_) => board.deletions_unavailable = true,
        }
        Self {
            spawner,
            entries: Vec::new(),
            next_incarnation: 1,
            retiring: Vec::new(),
            board: Arc::new(Mutex::new(board)),
            app_dir: app_dir.to_path_buf(),
            loaded: false,
            quitting: false,
            layout: 0,
            #[cfg(test)]
            hook: None,
        }
    }

    pub fn deletion_gate(&self) -> DeletionGate {
        DeletionGate {
            board: Arc::clone(&self.board),
            app_dir: self.app_dir.clone(),
        }
    }

    pub fn deletions_unavailable(&self) -> bool {
        lock(&self.board).deletions_unavailable
    }

    pub(crate) fn orphan_intents(&self) -> Vec<String> {
        if !self.loaded || self.quitting {
            return Vec::new();
        }
        let saved_ids = self
            .entries
            .iter()
            .filter(|entry| !entry.removed)
            .map(|entry| entry.saved.id.clone())
            .collect::<Pending>();
        self.deletion_gate().orphan_ids(&saved_ids)
    }

    pub(crate) fn begin_orphan_recovery(&self, id: &str) -> Option<OrphanRecoveryTarget> {
        if !self.loaded || self.quitting || self.entry(id).is_some_and(|entry| !entry.removed) {
            return None;
        }
        let trackers = self
            .retiring
            .iter()
            .filter(|r| r.id == id)
            .map(|r| Arc::clone(&r.tracker))
            .collect::<Vec<_>>();
        let saved_ids = self
            .entries
            .iter()
            .filter(|entry| !entry.removed)
            .map(|entry| entry.saved.id.clone())
            .collect::<Pending>();
        self.deletion_gate()
            .begin_orphan_recovery(id, &saved_ids, trackers)
    }

    pub(crate) fn deletion_target(&self, id: &str) -> Option<DeletionTarget> {
        let entry = self.entry(id)?;
        if self.quitting || entry.removed || self.deletions_unavailable() {
            return None;
        }
        Some(DeletionTarget {
            gate: self.deletion_gate(),
            id: id.into(),
            incarnation: entry.incarnation,
            current: entry.supervisor.as_ref()?.tracker(),
            stop: Some(entry.supervisor.as_ref()?.stop_receipt()),
            predecessors: self.predecessors(id),
        })
    }

    #[cfg(any(windows, test))]
    pub(crate) fn begin_regeneration(&self, id: &str, vault: &str) -> Option<RegenerationTarget> {
        let target = self.deletion_target(id)?;
        let entry = self.entry(id)?;
        let snapshot = entry.supervisor.as_ref()?.snapshot();
        if !matches!(snapshot.state, ServerState::Running | ServerState::Stopped)
            || entry.saved.vault_path != vault
            || entry.hold.is_some()
            || target.predecessors.iter().any(|tracker| !tracker.settled())
        {
            return None;
        }
        let mut board = lock(&self.board);
        if board.quitting
            || board.unusable.is_some()
            || board.deletion_block(id).is_some()
            || board
                .regenerating
                .get(id)
                .is_some_and(RegenerationGate::blocks_start)
        {
            return None;
        }
        board
            .regenerating
            .insert(id.into(), RegenerationGate::Active { restart: true });
        board
            .slots
            .get_mut(&entry.incarnation)
            .expect("current slot")
            .epoch += 1;
        Some(RegenerationTarget {
            target,
            release: true,
        })
    }

    #[cfg(windows)]
    pub(crate) fn regeneration_restart_baseline(
        &self,
        id: &str,
    ) -> Option<(Incarnation, u64, u64)> {
        let entry = self.entry(id)?;
        let seq = entry.supervisor.as_ref()?.snapshot().seq;
        let launches = lock(&self.board).slots.get(&entry.incarnation)?.launches;
        Some((entry.incarnation, seq, launches))
    }

    /// The only way the manager changes the board: one critical section, nothing waited for in it.
    fn write_board<R>(&mut self, change: impl FnOnce(&mut Board) -> R) -> R {
        let mut board = lock(&self.board);
        let result = change(&mut board);
        #[cfg(test)]
        if let Some(hook) = self.hook.as_mut() {
            hook(&board);
        }
        result
    }

    fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.saved.id == id)
    }

    fn next(&mut self) -> Incarnation {
        let incarnation = self.next_incarnation;
        self.next_incarnation += 1;
        incarnation
    }

    fn spawn(&mut self, id: &str, incarnation: Incarnation) -> Supervisor {
        let source = BoardSource {
            board: Arc::clone(&self.board),
            incarnation,
            prepared: None,
        };
        self.spawner.spawn(id, incarnation, Box::new(source))
    }

    /// The trackers of every earlier supervisor of `id` that may not have ended with its child.
    fn predecessors(&self, id: &str) -> Vec<Arc<Tracker>> {
        self.retiring
            .iter()
            .filter(|r| r.id == id && !r.tracker.settled())
            .map(|r| Arc::clone(&r.tracker))
            .collect()
    }

    /// Takes a valid settings file as the saved settings (see the module notes for what each kind
    /// of change does). Decided first, then written to the board at once; the supervisors are made,
    /// stopped and retired only after that. Returns what changed, for the log.
    pub fn apply(&mut self, settings: &Settings) -> Vec<Change> {
        let mut changes = Vec::new();
        if self.quitting {
            return changes;
        }
        let before = self.layout_key();
        let mut inserts: Vec<(Incarnation, Slot)> = Vec::new();
        // (incarnation, settings, hold, withdraw the right to start)
        let mut updates: Vec<(Incarnation, Instance, Option<Hold>, bool)> = Vec::new();
        let mut retired: Vec<Incarnation> = Vec::new();
        let mut to_spawn: Vec<(String, Incarnation)> = Vec::new();
        let mut to_halt: Vec<String> = Vec::new();
        let mut to_quit: Vec<(String, Supervisor)> = Vec::new();
        for wanted in &settings.instances {
            let at = self.entries.iter().position(|e| e.saved.id == wanted.id);
            match at {
                None => {
                    let incarnation = self.next();
                    inserts.push((
                        incarnation,
                        Slot {
                            instance: wanted.clone(),
                            hold: None,
                            retired: false,
                            epoch: 0,
                            applied: None,
                            launches: 0,
                            predecessors: Vec::new(),
                        },
                    ));
                    self.entries.push(Entry {
                        saved: wanted.clone(),
                        baseline_target: wanted.vault_path.clone(),
                        hold: None,
                        removed: false,
                        snapshot: Snapshot::initial(),
                        incarnation,
                        supervisor: None,
                    });
                    to_spawn.push((wanted.id.clone(), incarnation));
                    changes.push(Change::Added(wanted.id.clone()));
                }
                Some(at) if self.entries[at].removed => {
                    // Named again after its removal: a new supervisor with a slot of its own (a new
                    // incarnation), so nothing of the old one carries over, and it waits for the old
                    // one to have ended before it starts anything.
                    let incarnation = self.next();
                    let predecessors = self.predecessors(&wanted.id);
                    let entry = &mut self.entries[at];
                    let hold = (!same_target(&entry.baseline_target, &wanted.vault_path))
                        .then_some(Hold::TargetChanged);
                    inserts.push((
                        incarnation,
                        Slot {
                            instance: wanted.clone(),
                            hold,
                            retired: false,
                            epoch: 0,
                            applied: None,
                            launches: 0,
                            predecessors,
                        },
                    ));
                    entry.saved = wanted.clone();
                    entry.hold = hold;
                    entry.removed = false;
                    entry.incarnation = incarnation;
                    entry.snapshot = Snapshot::initial();
                    to_spawn.push((wanted.id.clone(), incarnation));
                    changes.push(Change::Readded(wanted.id.clone()));
                    if hold.is_some() {
                        changes.push(Change::TargetHeld(wanted.id.clone()));
                    }
                }
                Some(at) => {
                    let entry = &mut self.entries[at];
                    let hold = (!same_target(&entry.baseline_target, &wanted.vault_path))
                        .then_some(Hold::TargetChanged);
                    let was = entry.hold;
                    entry.saved = wanted.clone();
                    entry.hold = hold;
                    let withdrawn = was.is_none() && hold.is_some();
                    updates.push((entry.incarnation, wanted.clone(), hold, withdrawn));
                    match (was, hold) {
                        (Some(_), None) => changes.push(Change::TargetRestored(wanted.id.clone())),
                        (Some(_), Some(_)) => {}
                        (None, Some(_)) => {
                            // Its server is not left running on the previous target.
                            to_halt.push(wanted.id.clone());
                            changes.push(Change::TargetHeld(wanted.id.clone()));
                        }
                        (None, None) => changes.push(Change::Updated(wanted.id.clone())),
                    }
                }
            }
        }
        // Instances no longer in the file: their supervisors are retired for good.
        for entry in &mut self.entries {
            if entry.removed || settings.instance(&entry.saved.id).is_some() {
                continue;
            }
            entry.removed = true;
            entry.hold = Some(Hold::Removed);
            retired.push(entry.incarnation);
            if let Some(supervisor) = entry.supervisor.take() {
                to_quit.push((entry.saved.id.clone(), supervisor));
            }
            changes.push(Change::Removed(entry.saved.id.clone()));
        }
        // The whole reload, at once; the file is usable again only with it.
        self.write_board(|board| {
            for (incarnation, slot) in inserts {
                board.slots.insert(incarnation, slot);
            }
            for (incarnation, instance, hold, withdrawn) in updates {
                if let Some(slot) = board.slots.get_mut(&incarnation) {
                    slot.instance = instance;
                    slot.hold = hold;
                    if withdrawn {
                        slot.epoch += 1;
                    }
                }
            }
            for incarnation in retired {
                if let Some(slot) = board.slots.get_mut(&incarnation) {
                    slot.retired = true;
                    slot.hold = Some(Hold::Removed);
                    slot.epoch += 1;
                }
            }
            board.unusable = None;
        });
        // Then, outside the lock: the new supervisors, the stops, the retirements.
        for (id, incarnation) in to_spawn {
            let supervisor = self.spawn(&id, incarnation);
            if let Some(entry) = self.entries.iter_mut().find(|e| e.saved.id == id) {
                entry.supervisor = Some(supervisor);
            }
        }
        for id in to_halt {
            if let Some(supervisor) = self.entry(&id).and_then(|e| e.supervisor.as_ref()) {
                supervisor.send(Command::Halt);
            }
        }
        for (id, supervisor) in to_quit {
            supervisor.request_quit();
            let tracker = supervisor.tracker();
            self.retiring.push(Retiring {
                id,
                supervisor,
                tracker,
            });
        }
        // The settings' order; removed instances after them, in the order they were.
        self.entries.sort_by_key(|entry| {
            settings
                .instances
                .iter()
                .position(|instance| instance.id == entry.saved.id)
                .unwrap_or(usize::MAX)
        });
        self.loaded = true;
        if self.layout_key() != before {
            self.layout += 1;
        }
        self.prune_retired();
        changes
    }

    /// A state of the operations thread, handed to the manager (the UI's one way to do it, Slice
    /// 2C-4 review round 2, R2-F1). `reading`: it is a new reading of the file (`None`: not a new
    /// one, or the tray quits); `late`: the result of a save whose result this UI had taken as not
    /// known (its thread ended first) and made the manager start nothing for.
    ///
    /// A new reading of a valid file is applied (a saved target change is held as ever); one of a
    /// file that cannot be used, or whose save's result is not known, changes no instance and
    /// starts nothing. A late result lifts nothing by itself (`late_result_lifts`): a save that took
    /// is a new reading and is applied as one; any other result says nothing of what the file holds
    /// now, so what was restricted stays restricted until a valid reading (the tray's restart when
    /// the operations thread has ended).
    pub fn take_reading(
        &mut self,
        reading: Option<(Option<&str>, Option<&Settings>)>,
        late: Option<&SaveOutcome>,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        match reading {
            Some((Some(code), _)) => self.load_failed(code),
            Some((None, Some(settings))) => changes = self.apply(settings),
            Some((None, None)) | None => {}
        }
        if let Some(outcome) = late {
            if late_result_lifts(outcome) && reading.is_none() {
                if let Some(settings) = self.saved_settings() {
                    changes = self.apply(&settings);
                }
            }
        }
        changes
    }

    /// The saved settings of the instances (in the settings' order), as the last valid reading had
    /// them; `None` before any.
    fn saved_settings(&self) -> Option<Settings> {
        if !self.loaded {
            return None;
        }
        Some(Settings {
            instances: self
                .entries
                .iter()
                .filter(|entry| !entry.removed)
                .map(|entry| entry.saved.clone())
                .collect(),
            ..Settings::default()
        })
    }

    /// The settings file could not be used: nothing changes for any instance, and nothing is
    /// started until a valid file is loaded (a start already prepared is not committed either).
    pub fn load_failed(&mut self, code: &str) {
        if self.quitting {
            return;
        }
        self.write_board(|board| {
            board.unusable = Some(code.to_owned());
            board.revoke_all();
        });
    }

    pub fn settings_error(&self) -> Option<String> {
        lock(&self.board).unusable.clone()
    }

    /// A valid settings file has been applied (so an invalid one now leaves earlier settings in
    /// force, rather than none).
    pub fn has_loaded(&self) -> bool {
        self.loaded
    }

    /// Changes when the menu needs other items.
    pub fn layout(&self) -> u64 {
        self.layout
    }

    fn layout_key(&self) -> Vec<(String, String, bool)> {
        self.entries
            .iter()
            .map(|e| (e.saved.id.clone(), e.saved.name.clone(), e.removed))
            .collect()
    }

    /// Joins the retired supervisors that have ended with their children seen to exit. One that
    /// could not confirm its child's exit is kept: an instance named again keeps waiting for it.
    fn prune_retired(&mut self) {
        let (done, busy): (Vec<_>, Vec<_>) = std::mem::take(&mut self.retiring)
            .into_iter()
            .partition(|r| r.supervisor.is_finished() && r.tracker.settled());
        self.retiring = busy;
        // Ended already: joining them returns at once.
        for retired in done {
            retired.supervisor.shutdown();
        }
    }

    /// A state report from a supervisor. Taken only from the instance's current supervisor (or, for
    /// a removed instance, from the one that is stopping its server), and only if it is newer than
    /// the last one taken; anything else is dropped.
    pub fn on_snapshot(&mut self, id: &str, incarnation: Incarnation, snapshot: Snapshot) -> bool {
        self.prune_retired();
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.saved.id == id && entry.incarnation == incarnation)
        else {
            return false;
        };
        if snapshot.seq <= entry.snapshot.seq {
            return false; // the same or an older report of the same supervisor, delivered late
        }
        entry.snapshot = snapshot;
        true
    }

    fn startable(&self, id: &str) -> Result<&Supervisor, Refusal> {
        if self.quitting {
            return Err(Refusal::Quitting);
        }
        let entry = self.entry(id).ok_or(Refusal::UnknownInstance)?;
        if entry.removed {
            return Err(Refusal::Held(Hold::Removed));
        }
        let board = lock(&self.board);
        if let Some(reason) = board.deletion_block(id) {
            return Err(Refusal::DeletionBlocked(reason));
        }
        if board
            .regenerating
            .get(id)
            .is_some_and(RegenerationGate::blocks_start)
        {
            return Err(Refusal::RegeneratingToken);
        }
        if let Some(hold) = entry.hold {
            return Err(Refusal::Held(hold));
        }
        if board.unusable.is_some() {
            return Err(Refusal::SettingsUnusable);
        }
        if board
            .slots
            .get(&entry.incarnation)
            .is_some_and(Slot::waits_for_previous)
        {
            return Err(Refusal::PreviousNotEnded);
        }
        entry
            .supervisor
            .as_ref()
            .ok_or(Refusal::Held(Hold::Removed))
    }

    pub fn start(&self, id: &str) -> Result<(), Refusal> {
        self.startable(id)?.send(Command::Start);
        Ok(())
    }

    /// Restarts a server that runs (`Running`, as the menu offers it; not one still starting).
    /// Checked when the click arrives, not when the menu was drawn: a server that has stopped
    /// meanwhile is not started by it.
    pub fn restart(&self, id: &str) -> Result<(), Refusal> {
        let supervisor = self.startable(id)?;
        if !self
            .entry(id)
            .is_some_and(|e| e.snapshot.state == ServerState::Running)
        {
            return Err(Refusal::NotRunning);
        }
        supervisor.send(Command::Restart);
        Ok(())
    }

    /// Stopping is always allowed for an instance in the settings (a held one included): it only
    /// ever ends the tray's own child, cancels a pending restart and acknowledges an error.
    pub fn stop(&self, id: &str) -> Result<(), Refusal> {
        if self.quitting {
            return Err(Refusal::Quitting);
        }
        let entry = self.entry(id).ok_or(Refusal::UnknownInstance)?;
        if let Some(RegenerationGate::Active { restart }) =
            lock(&self.board).regenerating.get_mut(id)
        {
            *restart = false;
        }
        match (&entry.supervisor, entry.removed) {
            (Some(supervisor), false) => supervisor.send(Command::Stop),
            _ => return Err(Refusal::Held(Hold::Removed)),
        }
        Ok(())
    }

    /// The instances Start All would start: stopped or in error, not held, settings usable.
    fn start_all_targets(&self) -> Vec<&Entry> {
        let board = lock(&self.board);
        if board.quitting || board.unusable.is_some() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| {
                !entry.removed
                    && board.deletion_block(&entry.saved.id).is_none()
                    && !board
                        .regenerating
                        .get(&entry.saved.id)
                        .is_some_and(RegenerationGate::blocks_start)
                    && entry.hold.is_none()
                    && entry.supervisor.is_some()
                    && !board
                        .slots
                        .get(&entry.incarnation)
                        .is_some_and(Slot::waits_for_previous)
                    && matches!(
                        entry.snapshot.state,
                        ServerState::Stopped | ServerState::Error(_)
                    )
            })
            .collect()
    }

    /// Starts every instance that is stopped or in error and may be started; a running one is not
    /// restarted, a held one is skipped. Returns the ids it asked to start.
    pub fn start_all(&self) -> Vec<String> {
        let targets = self.start_all_targets();
        for entry in &targets {
            if let Some(supervisor) = &entry.supervisor {
                supervisor.send(Command::Start);
            }
        }
        targets.iter().map(|entry| entry.saved.id.clone()).collect()
    }

    /// Asks every supervisor to stop its server and to cancel a pending restart, each on its own:
    /// nobody waits for anybody. An error that is shown stays shown (`Command::Halt`).
    pub fn stop_all(&self) -> Vec<String> {
        if self.quitting {
            return Vec::new();
        }
        lock(&self.board)
            .regenerating
            .values_mut()
            .for_each(|gate| {
                if let RegenerationGate::Active { restart } = gate {
                    *restart = false;
                }
            });
        let mut asked = Vec::new();
        for entry in self.entries.iter().filter(|e| !e.removed) {
            if let Some(supervisor) = &entry.supervisor {
                supervisor.send(Command::Halt);
                asked.push(entry.saved.id.clone());
            }
        }
        asked
    }

    /// At the tray's start, once: the instances whose `server_autostart` is on. Each start is its
    /// own; one that fails says so in its own state and keeps no other from starting.
    pub fn autostart(&self) -> Vec<String> {
        let mut started = Vec::new();
        for entry in &self.entries {
            if entry.saved.server_autostart {
                if let Ok(supervisor) = self.startable(&entry.saved.id) {
                    supervisor.send(Command::Start);
                    started.push(entry.saved.id.clone());
                }
            }
        }
        started
    }

    pub fn can_start_all(&self) -> bool {
        !self.start_all_targets().is_empty()
    }

    pub fn can_stop_all(&self) -> bool {
        !self.quitting
            && self.entries.iter().any(|entry| {
                !entry.removed
                    && (is_live(&entry.snapshot.state)
                        || matches!(
                            entry.snapshot.state,
                            ServerState::Error(ErrorKind::Crashed {
                                will_restart: true,
                                ..
                            })
                        ))
            })
    }

    /// Every instance as the menu and the settings dialog show it, made at once: the saved settings,
    /// the supervisor's last report taken, and what its running server was started with, all read
    /// in one critical section of the board (Slice 2C-3, review round 1), so a report of one start is
    /// never joined with the record of another. Nothing else is done under the lock: no Windows
    /// call, no message, no command, no file.
    pub fn statuses(&self) -> Vec<Status> {
        self.reconcile_regeneration_recovery();
        let board = lock(&self.board);
        self.entries
            .iter()
            .map(|entry| {
                let slot = board.slots.get(&entry.incarnation);
                let record = slot.and_then(|slot| slot.applied.as_ref());
                let applied = applied_settings(&entry.snapshot, record);
                let (restart_needed, hosts_changed) = match &applied {
                    AppliedSettings::Confirmed(running) => (
                        server_fields_differ(running, &entry.saved),
                        hosts_differ(running, &entry.saved),
                    ),
                    AppliedSettings::NotRunning | AppliedSettings::Unconfirmed => (false, false),
                };
                Status {
                    id: entry.saved.id.clone(),
                    saved: entry.saved.clone(),
                    snapshot: entry.snapshot.clone(),
                    hold: entry.hold,
                    deletion_block: board.deletion_block(&entry.saved.id),
                    regeneration: board
                        .regenerating
                        .get(&entry.saved.id)
                        .map(|gate| match gate {
                            RegenerationGate::Active { .. } => RegenerationStatus::Running,
                            RegenerationGate::AwaitingExit { .. } => {
                                RegenerationStatus::AwaitingExit
                            }
                            RegenerationGate::Recovered => RegenerationStatus::Recovered,
                        }),
                    applied,
                    restart_needed,
                    hosts_changed,
                    previous: match slot {
                        Some(slot) if !entry.removed => slot.previous(),
                        _ => Previous::Ended,
                    },
                    incarnation: entry.incarnation,
                }
            })
            .collect()
    }

    fn reconcile_regeneration_recovery(&self) {
        let mut board = lock(&self.board);
        if board.quitting {
            return;
        }
        let recovered = board
            .regenerating
            .iter()
            .filter_map(|(id, gate)| {
                let RegenerationGate::AwaitingExit {
                    incarnation,
                    trackers,
                } = gate
                else {
                    return None;
                };
                let current_slot_matches = board
                    .slots
                    .get(incarnation)
                    .is_some_and(|slot| slot.instance.id == *id);
                let current_confirmed = trackers
                    .first()
                    .is_some_and(|tracker| tracker.child_exit_confirmed());
                let predecessors_settled = trackers.iter().skip(1).all(|tracker| tracker.settled());
                (current_slot_matches && current_confirmed && predecessors_settled)
                    .then(|| id.clone())
            })
            .collect::<Vec<_>>();
        for id in recovered {
            board.regenerating.insert(id, RegenerationGate::Recovered);
        }
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// Close launch admission even when a window message reenters a borrowed UI.
    #[cfg(windows)]
    pub(crate) fn launch_quit_gate(&self) -> impl Fn() + 'static {
        let board = Arc::clone(&self.board);
        move || Self::close_launches(&board)
    }

    fn close_launches(board: &SharedBoard) {
        let mut board = lock(board);
        if !board.quitting {
            board.quitting = true;
            board.revoke_all();
        }
    }

    /// The quit begins, irreversibly: no operation is accepted any more, no start is committed any
    /// more (the board says so first), and every supervisor (those of removed instances included)
    /// is asked to stop its server and end, all at once. They are handed over to be waited for off
    /// this thread (`finish_all`).
    pub fn begin_quit(&mut self) -> Vec<Supervisor> {
        self.quitting = true;
        Self::close_launches(&self.board);
        let mut all: Vec<Supervisor> = self
            .entries
            .iter_mut()
            .filter_map(|entry| entry.supervisor.take())
            .collect();
        all.extend(self.retiring.drain(..).map(|r| r.supervisor));
        for supervisor in &all {
            supervisor.request_quit();
        }
        all
    }
}

/// Waits for every supervisor to finish its stop, together, until `deadline` at the latest: the
/// wait is as long as the slowest stop (each bounded by its own stop and kill timeouts), never their
/// sum. `true` only when every one ended cleanly (`Finish::Clean`): one that ran out of time,
/// panicked or could not confirm its child's exit makes the quit incomplete (exit code 7, in the
/// tray and in the headless host alike).
pub fn finish_all(supervisors: Vec<Supervisor>, deadline: Instant) -> bool {
    finish_each(supervisors, deadline)
        .iter()
        .all(|finish| *finish == Finish::Clean)
}

/// `finish_all`, with how each one ended.
pub fn finish_each(supervisors: Vec<Supervisor>, deadline: Instant) -> Vec<Finish> {
    for supervisor in &supervisors {
        supervisor.request_quit();
    }
    supervisors
        .into_iter()
        .map(|supervisor| supervisor.finish_by(deadline))
        .collect()
}

#[cfg(test)]
mod tests;
