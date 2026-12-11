//! What the settings dialog shows (Issue #105, Slice 2C-3), as pure data and pure functions: the
//! snapshot the UI thread hands to the dialog, the texts made from it, and which instance stays
//! selected when it changes. Nothing here touches Windows, a file or a channel.
//!
//! The snapshot (`DialogSnapshot`) is made by the UI thread from what it owns, in one go under its
//! borrow (`ui`), and is read only: the dialog's window never reaches the manager, the controller or
//! a supervisor. It holds no secret: the instances' saved settings, the settings a running server
//! was started with, the supervisors' reports and the tray's own state. No token, no token path, no
//! approval (the approvals file is the Native Host's and is not read; Slice 2C-5/2C-6).
//!
//! The display contract (what is never confused or guessed):
//! - saved and applied are two columns. "Applied" is what the instance's running server was started
//!   with (the manager's record of its last committed start), shown only while the supervisor
//!   reports it `Running`; while it starts or stops it is "not known" / "not shown", and with no
//!   server it says there is none. A saved value is never shown as the applied one;
//! - the vault's publication approval is not known here and is never inferred, not from a running
//!   server, not from a missing refusal. The one fact shown is the server's own refusal at its last
//!   start, as its code, labelled as that;
//! - `allow_hosts` are Host header names, never described as client addresses;
//! - the state of a stopped or failed operations thread is said as such: the settings shown are
//!   then the last ones read, not the file's current content;
//! - the running server's approval generation (Slice 2C-6B) is the one its own child said for the
//!   very start whose applied settings are shown, and it is compared only with a Native Host status
//!   that belongs to the selection now; anything less is "unverified". A match is an observation
//!   of the last status read, never a statement that reads succeed or that a target is readable.

use crate::admin::{AdminOutcome, AdminReport, AdminResult, Relation, StatusReport, TargetState};
use crate::dialog_layout::RowKind;
use crate::draft::{Draft, Field, Problem};
use crate::i18n::{fill, t, Key, Lang};
use crate::manager::{AppliedSettings, Status};
use crate::settings::{endpoint, same_target, Conflict, Disk, Instance, SaveOutcome};
use crate::state::{ServerState, VaultStatus};
use crate::view::{instance_note, instance_word, settings_file_line, summary_text, SettingsNote};

/// The operations thread (which reads the settings file), as the dialog may say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerHealth {
    /// It has not reported its first reading yet.
    Reading,
    /// It runs: the settings shown are its latest reading.
    Live,
    /// It ended (a panic, or it was lost): nothing is read any more; the settings shown are the
    /// last ones it read.
    Ended,
}

/// One instance as the dialog shows it: the manager's view, made in one critical section of its
/// board (`InstanceManager::statuses`): the saved settings, the supervisor's latest report, the
/// hold, and what its running server was started with (`Status::applied`, confirmed only for the
/// start that report names).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSnapshot {
    pub status: Status,
}

/// Everything the dialog shows, made at once by the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogSnapshot {
    /// In the order of the settings; removed instances after them (the manager's order).
    pub instances: Vec<InstanceSnapshot>,
    pub settings: SettingsNote,
    pub controller: ControllerHealth,
    /// A valid settings file has been taken at least once (an empty list is then "no instance",
    /// not "not read").
    pub loaded: bool,
    /// What the dialog may edit and save, and its save's state (Slice 2C-4).
    pub edit: EditSource,
    pub admin: AdminView,
    pub revision: u64,
    pub deletions_available: bool,
    pub deleting: bool,
    pub deletion: Option<crate::controller::DeleteReport>,
    pub orphan_ids: Vec<String>,
    pub orphan_recovery: Option<crate::controller::OrphanRecoveryReport>,
    pub orphan_recovery_busy: bool,
    pub orphan_recovery_id: Option<String>,
}

/// The selected saved instance's publication state, supplied only by a correlated Native Host
/// result. The dialog checks `instance_id` and `target` again before displaying it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdminView {
    pub instance_id: Option<String>,
    pub target: Option<String>,
    pub revision: Option<u64>,
    pub selection_epoch: Option<u64>,
    pub state: ApprovalView,
    pub last: Option<AdminReport>,
    pub last_target: Option<String>,
    /// A later attempt that changed nothing (not started, rejected), shown beside `last` without
    /// taking its place (review round 2, R2-03).
    pub attempt: Option<AdminReport>,
    pub busy: bool,
    pub changing: bool,
    pub controller_ended: bool,
    pub dispatch_ack: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ApprovalView {
    #[default]
    Unchecked,
    Checking,
    Known(StatusReport),
    Failed(String),
    Unknown,
}

/// What the dialog's draft is made from and whether it may be saved (Slice 2C-4), made by the UI
/// thread with the rest of the snapshot, for the dialog of one generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSource {
    /// The operations thread's last valid reading (the settings in force) and whether there was a
    /// file: the basis of a draft. `None` before any valid reading.
    pub basis: Option<Disk>,
    pub writable: Writable,
    /// This dialog's save, if it asked for one.
    pub save: SaveView,
}

impl Default for EditSource {
    fn default() -> Self {
        Self {
            basis: None,
            writable: Writable::Reading,
            save: SaveView::Idle,
        }
    }
}

/// Whether a save can be asked for now, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writable {
    Yes,
    /// The file has not been read yet.
    Reading,
    /// The file cannot be used now (invalid, version 1, an unknown version, unreadable): nothing
    /// is saved over it; it is fixed outside the tray (Slice 2C-8 will do more).
    Unusable,
    /// The operations thread ended: nothing can be saved or read any more.
    Ended,
    /// The last save's result is not known (review round 1, S2C4-04): nothing is saved until a
    /// reload has read a valid file.
    SaveUnknown,
    /// The tray quits.
    Quitting,
}

/// This dialog's save as the UI thread knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveView {
    Idle,
    /// Handed to the operations thread; its result has not come.
    Saving(u64),
    /// Its result. `applied`: a save that took was handed to the instance manager.
    Done {
        id: u64,
        outcome: SaveOutcome,
        applied: bool,
    },
    /// The UI did not hand it on (the operations thread is gone, the tray quits, another save
    /// runs, the dialog is not the one shown): nothing was written.
    NotSent(u64),
}

/// What became of the dialog's own save `pending`, as a snapshot says it: nothing yet (it runs, or
/// the snapshot is about another request: an earlier one's, or none), its result, or that it was
/// never handed on. Only the request the dialog is waiting for settles it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Done { outcome: SaveOutcome, applied: bool },
    NotSent,
}

/// The save state the UI tells the dialog of `generation`: its save that runs (`running`: the
/// generation and id in flight), else the last result if it is that generation's (`last`), else
/// nothing. Another generation's save or result is never told to it.
pub fn view_for(
    generation: u64,
    running: Option<(u64, u64)>,
    last: Option<(u64, &SaveView)>,
) -> SaveView {
    match (running, last) {
        (Some((of, id)), _) if of == generation => SaveView::Saving(id),
        (_, Some((of, view))) if of == generation => view.clone(),
        _ => SaveView::Idle,
    }
}

/// The dialog's own save as it follows it (review round 1, S2C4-08): the request it waits for,
/// and one whose result came as "not known" (its thread ended first) and whose real result may
/// still come. Only these two ids are ever looked at; each settles once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SaveTrack {
    pub pending: Option<u64>,
    pub unknown: Option<u64>,
}

/// What a snapshot settles for a `SaveTrack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The result of the request waited for (it may be "not known").
    Settled(Settled),
    /// The real result of a request first said to be "not known".
    Late(Settled),
}

impl SaveTrack {
    /// A new request is waited for: an earlier "not known" one is no longer followed (only one
    /// save at a time, and a new one is asked for only when saving is allowed again).
    pub fn start(&mut self, id: u64) {
        self.pending = Some(id);
        self.unknown = None;
    }

    pub fn on_view(&mut self, view: &SaveView) -> Option<Resolution> {
        if let Some(pending) = self.pending {
            if let Some(settled) = settled(pending, view) {
                self.pending = None;
                if matches!(
                    &settled,
                    Settled::Done {
                        outcome: SaveOutcome::Unknown,
                        ..
                    }
                ) {
                    self.unknown = Some(pending);
                }
                return Some(Resolution::Settled(settled));
            }
            return None;
        }
        let unknown = self.unknown?;
        match settled(unknown, view) {
            Some(Settled::Done { outcome, applied }) if outcome != SaveOutcome::Unknown => {
                self.unknown = None;
                Some(Resolution::Late(Settled::Done { outcome, applied }))
            }
            _ => None,
        }
    }
}

pub fn settled(pending: u64, view: &SaveView) -> Option<Settled> {
    match view {
        SaveView::Done {
            id,
            outcome,
            applied,
        } if *id == pending => Some(Settled::Done {
            outcome: outcome.clone(),
            applied: *applied,
        }),
        SaveView::NotSent(id) if *id == pending => Some(Settled::NotSent),
        _ => None,
    }
}

/// The snapshot of what the UI owns, from the same `statuses` its menu is drawn from. Nothing to
/// edit yet (`EditSource::default`): the UI sets `edit`.
pub fn snapshot(
    statuses: Vec<Status>,
    settings: SettingsNote,
    controller: ControllerHealth,
    loaded: bool,
) -> DialogSnapshot {
    DialogSnapshot {
        instances: statuses
            .into_iter()
            .map(|status| InstanceSnapshot { status })
            .collect(),
        settings,
        controller,
        loaded,
        edit: EditSource::default(),
        admin: AdminView::default(),
        revision: 0,
        deletions_available: true,
        deleting: false,
        deletion: None,
        orphan_ids: Vec::new(),
        orphan_recovery: None,
        orphan_recovery_busy: false,
        orphan_recovery_id: None,
    }
}

pub fn deletion_notice(snapshot: &DialogSnapshot, lang: Lang) -> Option<String> {
    use crate::controller::DeleteOutcome;
    use crate::deletions::RecordOutcome;

    if snapshot.deleting {
        return Some(t(lang, Key::DeleteRunning));
    }
    let report = snapshot.deletion.as_ref()?;
    let key = match &report.outcome {
        DeleteOutcome::Done => Key::DeleteDone,
        DeleteOutcome::IntentClear(_) => Key::DeleteClearUnconfirmed,
        DeleteOutcome::Unknown
        | DeleteOutcome::Intent(RecordOutcome::Unknown)
        | DeleteOutcome::Save(crate::settings::SaveOutcome::Unknown) => Key::DeleteUnknown,
        DeleteOutcome::SettingsChanged => Key::DeleteSettingsChanged,
        DeleteOutcome::Cancelled => Key::DeleteInterrupted,
        DeleteOutcome::Intent(_) => Key::DeleteIntentFailed,
        DeleteOutcome::Stop(_) => Key::DeleteStopFailed,
        DeleteOutcome::Forget => Key::DeleteForgetFailed,
        DeleteOutcome::Save(_) => Key::DeleteSaveFailed,
    };
    Some(fill(lang, key, &[("id", &report.request.instance_id)]))
}

pub fn orphan_notice(snapshot: &DialogSnapshot, lang: Lang) -> Option<String> {
    if snapshot.orphan_recovery_busy {
        let id = snapshot.orphan_recovery_id.as_deref()?;
        return Some(fill(lang, Key::OrphanRecovering, &[("id", id)]));
    }
    if let Some(report) = snapshot.orphan_recovery.as_ref().filter(|report| {
        snapshot
            .orphan_ids
            .first()
            .is_none_or(|id| id == &report.instance_id)
    }) {
        let key = orphan_outcome_key(&report.outcome);
        return Some(fill(lang, key, &[("id", &report.instance_id)]));
    }
    let id = displayed_orphan_target(snapshot)?;
    let count = snapshot.orphan_ids.len().saturating_sub(1).to_string();
    Some(fill(
        lang,
        Key::OrphanSummary,
        &[("id", id), ("count", &count)],
    ))
}

/// The one ID named by the current orphan summary. UI actions must carry this value and let the
/// manager reject it if it disappeared; they must never replace it with a newer first ID.
pub fn displayed_orphan_target(snapshot: &DialogSnapshot) -> Option<&str> {
    if snapshot.orphan_recovery_busy {
        None
    } else {
        snapshot.orphan_ids.first().map(String::as_str)
    }
}

pub(crate) fn orphan_recovery_target_matches(snapshot: &DialogSnapshot, expected: &str) -> bool {
    displayed_orphan_target(snapshot) == Some(expected)
}

fn orphan_outcome_key(outcome: &crate::controller::OrphanRecoveryOutcome) -> Key {
    use crate::controller::OrphanRecoveryOutcome as Outcome;
    use crate::deletions::RecordOutcome;
    match outcome {
        Outcome::Done => Key::OrphanRecovered,
        Outcome::ExitUnconfirmed => Key::OrphanExitUnconfirmed,
        Outcome::Unknown | Outcome::Intent(RecordOutcome::Unknown | RecordOutcome::Unavailable) => {
            Key::OrphanStateUnconfirmed
        }
        _ => Key::OrphanRecoveryFailed,
    }
}

/// Whether a save may be asked for, from what the UI thread knows (in this order: the quit, the
/// end of the operations thread, its first reading, the file's state).
pub fn writable(
    quitting: bool,
    controller: ControllerHealth,
    save_unknown: bool,
    file_usable: bool,
    basis: Option<&Disk>,
) -> Writable {
    if quitting {
        Writable::Quitting
    } else if controller == ControllerHealth::Ended {
        Writable::Ended
    } else if controller == ControllerHealth::Reading {
        Writable::Reading
    } else if save_unknown {
        Writable::SaveUnknown
    } else if !file_usable || basis.is_none() {
        Writable::Unusable
    } else {
        Writable::Yes
    }
}

/// A field's name, as its row's label says it.
pub fn field_key(field: Field) -> Key {
    match field {
        Field::Name => Key::FieldName,
        Field::Description => Key::FieldDescription,
        Field::TargetVault => Key::FieldTargetVault,
        Field::ListenPort => Key::FieldListenPort,
        Field::AllowHosts => Key::FieldAllowHosts,
        Field::ServerAutostart => Key::FieldServerAutostart,
    }
}

/// The page a field is on.
pub fn field_page(field: Field) -> usize {
    match field {
        Field::AllowHosts => 1,
        _ => 0,
    }
}

/// The row of `TABS[field_page(field)]` that edits `field`.
pub fn field_row(field: Field) -> usize {
    rows(TABS[field_page(field)].0)
        .iter()
        .position(|row| row.edit == Some(field))
        .expect("every field has its row")
}

/// An instance's name in the list and in messages: as typed (an empty one said so).
fn draft_name(lang: Lang, name: &str) -> String {
    if name.is_empty() {
        t(lang, Key::DialogNoName)
    } else {
        name.to_owned()
    }
}

/// The list with a draft: the draft's instances in its order (their names as typed, marked when
/// they differ from what is saved; a new one's state "new, not saved"), then the instances the
/// manager still lists that the file no longer has (removed: shown, not editable). Without a draft,
/// the snapshot's list.
pub fn edit_rows(snapshot: &DialogSnapshot, draft: Option<&Draft>, lang: Lang) -> Vec<ListRow> {
    let Some(draft) = draft else {
        return list_rows(snapshot, lang);
    };
    let status_of = |id: &str| {
        snapshot
            .instances
            .iter()
            .find(|instance| instance.status.id == id)
    };
    let mut rows: Vec<ListRow> = draft
        .instances()
        .iter()
        .map(|instance| {
            let name = draft_name(lang, &instance.name);
            let changed = !draft.changed(&instance.id).is_empty();
            ListRow {
                id: instance.id.clone(),
                name: if changed {
                    fill(lang, Key::ListUnsaved, &[("name", &name)])
                } else {
                    name
                },
                state: match status_of(&instance.id) {
                    Some(listed) if !draft.is_new(&instance.id) => {
                        instance_word(lang, &listed.status)
                    }
                    _ => t(lang, Key::DialogStateNew),
                },
            }
        })
        .collect();
    for listed in &snapshot.instances {
        if draft.get(&listed.status.id).is_none() {
            rows.push(ListRow {
                id: listed.status.id.clone(),
                name: listed.status.saved.name.clone(),
                state: instance_word(lang, &listed.status),
            });
        }
    }
    rows
}

/// The read-only values of an instance added in the draft (it has no saved settings and no server
/// yet), in the order of `values`: what would be saved or applied is "not saved".
pub fn unsaved_values(tab: Tab, id: &str, lang: Lang) -> Vec<String> {
    let not_saved = || t(lang, Key::ValueNotSaved);
    let count = value_count(rows(tab));
    let mut values = vec![not_saved(); count];
    match tab {
        Tab::General => {
            values[8] = id.to_owned();
            values[12] = t(lang, Key::ValueNone);
        }
        Tab::Access => {
            values[3] = t(lang, Key::ValuePublicationUnknown);
            values[4] = t(lang, Key::ValueNone);
            values[6] = t(lang, Key::ValueUnknown);
            values[7] = t(lang, Key::ValueUnknown);
            values[8] = t(lang, Key::ValueNone);
            values[9] = t(lang, Key::GenerationNotRunning);
            values[10] = t(lang, Key::GenerationNotRunning);
        }
        Tab::Connect => values[2] = id.to_owned(),
    }
    values
}

/// The Native Host's current status, never inferred from a server's Running state. A result
/// belongs to the saved instance and target named here; a stale snapshot displays Unchecked.
pub fn admin_values(
    view: &AdminView,
    id: &str,
    target: &str,
    revision: u64,
    epoch: u64,
    lang: Lang,
) -> [String; 4] {
    let current = view.instance_id.as_deref() == Some(id)
        && view.target.as_deref() == Some(target)
        && view.revision == Some(revision)
        && view.selection_epoch == Some(epoch);
    let state = if current {
        &view.state
    } else {
        &ApprovalView::Unchecked
    };
    let (approval, target_state, generation) = match state {
        ApprovalView::Unchecked => (Key::AdminUnchecked, Key::ValueUnknown, None),
        ApprovalView::Checking => (Key::AdminChecking, Key::ValueUnknown, None),
        ApprovalView::Failed(_) => (Key::AdminStatusFailed, Key::ValueUnknown, None),
        ApprovalView::Unknown => (Key::AdminStatusUnknown, Key::ValueUnknown, None),
        ApprovalView::Known(report) => {
            let approval = match report.approval {
                Relation::None => Key::AdminNone,
                Relation::ThisTarget => Key::AdminThisTarget,
                Relation::OtherTarget => Key::AdminOtherTarget,
                Relation::TargetUnverified => Key::AdminTargetUnverified,
            };
            let target = match report.target {
                TargetState::Present => Key::AdminTargetPresent,
                TargetState::Missing => Key::AdminTargetMissing,
                TargetState::Unavailable => Key::AdminTargetUnavailable,
                TargetState::Unsupported => Key::AdminTargetUnsupported,
            };
            (approval, target, report.generation.as_deref())
        }
    };
    let mut last = view
        .last
        .as_ref()
        .filter(|report| report.request.instance_id == id)
        .map(|report| admin_result_text(&report.outcome, lang))
        .unwrap_or_else(|| {
            t(
                lang,
                if view.controller_ended {
                    Key::AdminControllerEnded
                } else {
                    Key::ValueNone
                },
            )
        });
    if let (Some(report), Some(previous_target)) = (view.last.as_ref(), view.last_target.as_deref())
    {
        if report.request.instance_id == id && !same_target(previous_target, target) {
            last.push_str("; ");
            last.push_str(&fill(
                lang,
                Key::AdminResultPriorTarget,
                &[("target", previous_target)],
            ));
        }
    }
    if let Some(attempt) = view
        .attempt
        .as_ref()
        .filter(|attempt| attempt.request.instance_id == id)
    {
        last.push_str("; ");
        last.push_str(&fill(
            lang,
            Key::AdminResultLatestAttempt,
            &[("result", &admin_result_text(&attempt.outcome, lang))],
        ));
    }
    let approval = match state {
        ApprovalView::Failed(code) if !code.is_empty() => format!("{} ({code})", t(lang, approval)),
        _ => t(lang, approval),
    };
    [
        approval,
        t(lang, target_state),
        generation.map(str::to_owned).unwrap_or_else(|| {
            t(
                lang,
                if matches!(state, ApprovalView::Known(report)
                if report.approval == Relation::None)
                {
                    Key::ValueNone
                } else {
                    Key::ValueUnknown
                },
            )
        }),
        last,
    ]
}

/// The status report of `view` if it is the selection's now (the same instance, saved target,
/// revision and selection epoch as `admin_values` asks), else `None`.
fn current_report<'a>(
    view: &'a AdminView,
    id: &str,
    target: &str,
    revision: u64,
    epoch: u64,
) -> Option<&'a StatusReport> {
    let current = view.instance_id.as_deref() == Some(id)
        && view.target.as_deref() == Some(target)
        && view.revision == Some(revision)
        && view.selection_epoch == Some(epoch);
    match &view.state {
        ApprovalView::Known(report) if current => Some(report),
        _ => None,
    }
}

/// The comparison of the running server's approval generation with the instance's approval now
/// (Slice 2C-6B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationCheck {
    /// No server process (stopped, in error, or not resumed yet).
    NotRunning,
    /// Not both known for the same start and the same selection: never a guess.
    Unverified,
    /// The current status says the instance has no approval.
    NoApproval,
    /// The generation the running server pinned is the instance's approval generation now.
    Match,
    /// Both are known and differ: the server keeps the generation it started with.
    Mismatch,
}

/// The generation the running server said it pinned: only while it is reported running, its
/// applied settings are confirmed for the start it reports (`AppliedSettings::Confirmed`: that
/// start's record) and the generation was said by that very start's child.
pub fn running_generation(instance: &InstanceSnapshot) -> Option<&str> {
    let status = &instance.status;
    match (&status.snapshot.state, &status.applied) {
        (ServerState::Running, AppliedSettings::Confirmed(_)) => {
            status.snapshot.generation.of(status.snapshot.launch)
        }
        _ => None,
    }
}

/// `GenerationCheck` for the instance, against the status of `view` only if it is the selection's
/// now (`current_report`).
pub fn generation_check(
    instance: &InstanceSnapshot,
    view: &AdminView,
    id: &str,
    target: &str,
    revision: u64,
    epoch: u64,
) -> GenerationCheck {
    let snapshot = &instance.status.snapshot;
    if snapshot.launch.is_none()
        || matches!(snapshot.state, ServerState::Stopped | ServerState::Error(_))
    {
        return GenerationCheck::NotRunning;
    }
    let Some(report) = current_report(view, id, target, revision, epoch) else {
        return GenerationCheck::Unverified;
    };
    if report.approval == Relation::None {
        return GenerationCheck::NoApproval;
    }
    match (running_generation(instance), report.generation.as_deref()) {
        (Some(running), Some(current)) if running == current => GenerationCheck::Match,
        (Some(_), Some(_)) => GenerationCheck::Mismatch,
        _ => GenerationCheck::Unverified,
    }
}

/// The Access page's two generation rows (Slice 2C-6B): the running server's approval generation
/// and its comparison with the selection's current status. When the running server was started
/// for another target than the saved one, the comparison says so: the status (and its relation)
/// is about the saved target, the running server's generation about what it was started with.
pub fn generation_values(
    instance: &InstanceSnapshot,
    view: &AdminView,
    id: &str,
    target: &str,
    revision: u64,
    epoch: u64,
    lang: Lang,
) -> [String; 2] {
    let check = generation_check(instance, view, id, target, revision, epoch);
    let running = match (check, running_generation(instance)) {
        (GenerationCheck::NotRunning, _) => t(lang, Key::GenerationNotRunning),
        (_, Some(generation)) => generation.to_owned(),
        (_, None) => t(lang, Key::GenerationUnverified),
    };
    let mut text = t(
        lang,
        match check {
            GenerationCheck::NotRunning => Key::GenerationNotRunning,
            GenerationCheck::Unverified => Key::GenerationUnverified,
            GenerationCheck::NoApproval => Key::GenerationNoApproval,
            GenerationCheck::Match => Key::GenerationMatch,
            GenerationCheck::Mismatch => Key::GenerationMismatch,
        },
    );
    if let (
        GenerationCheck::Match | GenerationCheck::Mismatch | GenerationCheck::NoApproval,
        Applied::Running(applied),
    ) = (check, applied(instance))
    {
        if !same_target(&applied.vault_path, target) {
            text.push_str("; ");
            text.push_str(&fill(
                lang,
                Key::GenerationAppliedTarget,
                &[("target", &applied.vault_path)],
            ));
        }
    }
    [running, text]
}

pub fn admin_result_text(outcome: &AdminOutcome, lang: Lang) -> String {
    let (key, code) = match outcome {
        AdminOutcome::NotStarted(_) => (Key::AdminResultNotStarted, None),
        AdminOutcome::Unknown(_) => (Key::AdminResultUnknown, None),
        AdminOutcome::Answered(AdminResult::Approved { .. }) => (Key::AdminResultApproved, None),
        AdminOutcome::Answered(AdminResult::Withdrawn { .. }) => (Key::AdminResultRevoked, None),
        AdminOutcome::Answered(AdminResult::Rejected { code }) => {
            (Key::AdminResultRejected, Some(code.as_str()))
        }
        AdminOutcome::Answered(AdminResult::Failed { code, .. }) => {
            (Key::AdminResultFailed, Some(code.as_str()))
        }
        AdminOutcome::Answered(AdminResult::Partial { code, .. }) => {
            (Key::AdminResultPartial, Some(code.as_str()))
        }
        AdminOutcome::Answered(AdminResult::Status(_))
        | AdminOutcome::Answered(AdminResult::Forgotten { .. }) => (Key::ValueNone, None),
    };
    let mut result = match code {
        Some(code) => format!("{} ({code})", t(lang, key)),
        None => t(lang, key),
    };
    let credentials_unknown = match outcome {
        AdminOutcome::Answered(AdminResult::Failed {
            effects: Some(effects),
            ..
        })
        | AdminOutcome::Answered(AdminResult::Partial { effects, .. }) => {
            effects.credentials == Some(crate::admin::CredentialEffect::Unknown)
        }
        _ => false,
    };
    if credentials_unknown {
        result.push_str(" — ");
        result.push_str(&t(lang, Key::AdminCredentialsUnknown));
    }
    result
}

/// What the draft changes, instance by instance ("name (fields)"; a new one "name (new)").
pub fn changes_text(draft: &Draft, lang: Lang) -> String {
    let separator = t(lang, Key::ListSeparator);
    draft
        .instances()
        .iter()
        .filter_map(|instance| {
            let changed = draft.changed(&instance.id);
            if changed.is_empty() {
                return None;
            }
            let fields = if draft.is_new(&instance.id) {
                t(lang, Key::ValueNewInstance)
            } else {
                changed
                    .into_iter()
                    .map(|field| t(lang, field_key(field)))
                    .collect::<Vec<_>>()
                    .join(&separator)
            };
            Some(fill(
                lang,
                Key::NoticeChangeOf,
                &[
                    ("name", &draft_name(lang, &instance.name)),
                    ("fields", &fields),
                ],
            ))
        })
        .collect::<Vec<_>>()
        .join(" ／ ")
}

/// Why a draft was not saved, in words: the instance, the field and what the rule asks for.
pub fn problem_text(problem: &Problem, draft: &Draft, lang: Lang) -> String {
    let reason = t(
        lang,
        match problem.code {
            "name" => Key::ErrName,
            "duplicate_name" => Key::ErrDuplicateName,
            "description" => Key::ErrDescription,
            "vault_path"
                if problem
                    .id
                    .as_deref()
                    .and_then(|id| draft.get(id))
                    .is_some_and(|instance| instance.vault_path.is_empty()) =>
            {
                Key::ErrVaultMissing
            }
            "vault_path" => Key::ErrVaultPath,
            "port_not_number" | "listen_port" => Key::ErrPort,
            "duplicate_port" => Key::ErrDuplicatePort,
            "allow_hosts" => Key::ErrHosts,
            "instances" => Key::ErrTooMany,
            "too_large" => Key::ErrTooLarge,
            "instance_id" | "duplicate_id" => Key::ErrId,
            _ => Key::ErrOther,
        },
    );
    let name = problem
        .id
        .as_deref()
        .and_then(|id| draft.get(id))
        .map(|instance| draft_name(lang, &instance.name));
    match (name, problem.field) {
        (Some(name), Some(field)) => fill(
            lang,
            Key::NoticeInvalidField,
            &[
                ("name", &name),
                ("field", &t(lang, field_key(field))),
                ("reason", &reason),
            ],
        ),
        (Some(name), None) => fill(
            lang,
            Key::NoticeInvalidInstance,
            &[("name", &name), ("reason", &reason)],
        ),
        (None, _) => fill(lang, Key::NoticeInvalid, &[("reason", &reason)]),
    }
}

/// What became of a save, in words. `held`: instances whose target the save changed (they are
/// stopped and held by the manager; their stop is reported apart, as their state).
pub fn outcome_text(outcome: &SaveOutcome, applied: bool, held: bool, lang: Lang) -> String {
    match outcome {
        SaveOutcome::Saved if !applied => t(lang, Key::NoticeSavedNotApplied),
        SaveOutcome::Saved if held => t(lang, Key::NoticeSavedTargetHeld),
        SaveOutcome::Saved => t(lang, Key::NoticeSaved),
        SaveOutcome::Refused(_) => t(lang, Key::NoticeSaveRefused),
        SaveOutcome::Conflict(Conflict::Changed) => t(lang, Key::NoticeConflictChanged),
        SaveOutcome::Conflict(Conflict::Removed) => t(lang, Key::NoticeConflictRemoved),
        SaveOutcome::Conflict(Conflict::Created) => t(lang, Key::NoticeConflictCreated),
        SaveOutcome::Conflict(Conflict::Unusable(code)) => {
            fill(lang, Key::NoticeConflictUnusable, &[("code", code)])
        }
        SaveOutcome::Conflict(Conflict::Unreadable) => t(lang, Key::NoticeConflictUnreadable),
        SaveOutcome::Failed => t(lang, Key::NoticeSaveFailed),
        SaveOutcome::Unknown => t(lang, Key::NoticeSaveUnknown),
    }
}

/// Why the draft cannot be saved now (`None`: it can).
pub fn read_only_text(writable: Writable, lang: Lang) -> Option<String> {
    match writable {
        Writable::Yes => None,
        Writable::Reading => Some(t(lang, Key::NoticeReadOnlyReading)),
        Writable::Unusable => Some(t(lang, Key::NoticeReadOnlyUnusable)),
        Writable::Ended => Some(t(lang, Key::NoticeReadOnlyEnded)),
        Writable::SaveUnknown => Some(t(lang, Key::NoticeReadOnlySaveUnknown)),
        Writable::Quitting => Some(t(lang, Key::TooltipQuitting)),
    }
}

/// The line of the draft's state: a message (a refusal, a result, the warning before unsaved
/// changes are thrown away, that the dialog cannot close while it saves); else a save that runs;
/// else why nothing can be saved; else what the draft changes, or that it changes nothing. (A save
/// that starts clears the message before it.)
pub fn notice_text(
    lang: Lang,
    saving: bool,
    message: Option<&str>,
    writable: Writable,
    draft: Option<&Draft>,
) -> String {
    if let Some(message) = message {
        return message.to_owned();
    }
    if saving {
        return t(lang, Key::NoticeSaving);
    }
    let changes = draft.filter(|draft| draft.dirty());
    match (read_only_text(writable, lang), changes) {
        (Some(why), Some(draft)) => fill(
            lang,
            Key::NoticeReadOnlyWithChanges,
            &[("why", &why), ("changes", &changes_text(draft, lang))],
        ),
        (Some(why), None) => why,
        (None, Some(draft)) => fill(
            lang,
            Key::NoticeDirty,
            &[("changes", &changes_text(draft, lang))],
        ),
        (None, None) => t(lang, Key::NoticeClean),
    }
}

/// The page area's text when no instance's details are shown: the file is being read, could not
/// be read, was read and names none, or none is selected.
pub fn empty_text(snapshot: &DialogSnapshot, lang: Lang) -> String {
    if !snapshot.instances.is_empty() {
        t(lang, Key::DialogNoSelection)
    } else if snapshot.controller == ControllerHealth::Reading {
        t(lang, Key::DialogReading)
    } else if !snapshot.loaded {
        t(lang, Key::DialogNotRead)
    } else {
        t(lang, Key::NoInstances)
    }
}

/// The three pages, in the tab control's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Access,
    Connect,
}

pub const TABS: [(Tab, Key); 3] = [
    (Tab::General, Key::DialogTabGeneral),
    (Tab::Access, Key::DialogTabAccess),
    (Tab::Connect, Key::DialogTabConnect),
];

/// One row of a page: its kind and its label (a header's and a note's text is fixed too).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// The label; for a note, its text; for the header, its first column's title (the second is
    /// always "applied to the running server").
    pub label: Option<Key>,
    /// The field its first value edits (Slice 2C-4): that value is then the draft's, typed in an
    /// editable control, never a value of the snapshot (`values` still gives the saved one there,
    /// which is not shown).
    pub edit: Option<Field>,
}

const fn row(kind: RowKind, label: Key) -> Row {
    Row {
        kind,
        label: Some(label),
        edit: None,
    }
}

const fn edit(kind: RowKind, label: Key, field: Field) -> Row {
    Row {
        kind,
        label: Some(label),
        edit: Some(field),
    }
}

/// The least height of a note, in lines (review round 1, S2C3-05: the English Host header note
/// took three lines at the minimum width). The dialog measures each note at its width and font and
/// gives it more when it needs more (`dialog::lines_needed`).
pub const NOTE_LINES: u8 = 3;

/// The header of a page whose first column is the draft (Slice 2C-4), and of one whose first column
/// is the saved settings (Connect: read only).
const HEADER_DRAFT: Row = Row {
    kind: RowKind::Header,
    label: Some(Key::DialogColumnDraft),
    edit: None,
};
const HEADER_SAVED: Row = Row {
    kind: RowKind::Header,
    label: Some(Key::DialogColumnSaved),
    edit: None,
};

/// The Host names' rows, in lines (one Host per line, `settings::MAX_ALLOW_HOSTS` of them at most:
/// more are scrolled to).
pub const HOST_LINES: u8 = 4;

pub const GENERAL: [Row; 10] = [
    HEADER_DRAFT,
    edit(RowKind::Dual, Key::FieldName, Field::Name),
    edit(RowKind::Dual, Key::FieldDescription, Field::Description),
    edit(
        RowKind::DualButton,
        Key::FieldTargetVault,
        Field::TargetVault,
    ),
    edit(RowKind::Dual, Key::FieldListenPort, Field::ListenPort),
    row(RowKind::Single, Key::FieldInstanceId),
    edit(
        RowKind::Single,
        Key::FieldServerAutostart,
        Field::ServerAutostart,
    ),
    row(RowKind::Single, Key::FieldRuntimeStatus),
    row(RowKind::Single, Key::FieldApplied),
    row(RowKind::Single, Key::FieldAttention),
];

pub const ACCESS: [Row; 14] = [
    HEADER_DRAFT,
    row(RowKind::Actions, Key::FieldPublication),
    row(RowKind::Note(4), Key::AdminHelp),
    edit(
        RowKind::TallDual(HOST_LINES),
        Key::FieldAllowHosts,
        Field::AllowHosts,
    ),
    row(RowKind::Single, Key::FieldHostsDifference),
    row(RowKind::Note(NOTE_LINES), Key::NoteAllowHostsMeaning),
    row(RowKind::Single, Key::FieldPublication),
    row(RowKind::Single, Key::FieldLastRefusal),
    row(RowKind::Single, Key::FieldSavedTarget),
    row(RowKind::Single, Key::FieldTargetState),
    row(RowKind::Single, Key::FieldApprovalGeneration),
    row(RowKind::Single, Key::FieldLastAdmin),
    row(RowKind::Single, Key::FieldRunningGeneration),
    row(RowKind::Single, Key::FieldGenerationCheck),
];

pub const CONNECT: [Row; 12] = [
    HEADER_SAVED,
    row(RowKind::Dual, Key::FieldEndpoint),
    row(RowKind::Single, Key::FieldInstanceId),
    row(RowKind::Single, Key::FieldConnectState),
    row(RowKind::Single, Key::FieldRuntimeStatus),
    row(RowKind::Single, Key::FieldPublication),
    row(RowKind::Single, Key::FieldGenerationCheck),
    row(RowKind::Actions, Key::FieldEndpoint),
    row(RowKind::Note(NOTE_LINES), Key::BearerToken),
    row(RowKind::Single, Key::TokenAvailability),
    row(RowKind::Note(NOTE_LINES), Key::TokenClipboardNote),
    row(RowKind::Note(NOTE_LINES), Key::NoteConnectLoopback),
];

pub fn rows(tab: Tab) -> &'static [Row] {
    match tab {
        Tab::General => &GENERAL,
        Tab::Access => &ACCESS,
        Tab::Connect => &CONNECT,
    }
}

/// How many values a page's rows hold, in order (a header and a note hold none).
pub fn value_count(rows: &[Row]) -> usize {
    rows.iter()
        .map(|row| match row.kind {
            RowKind::Single => 1,
            RowKind::Dual | RowKind::DualButton | RowKind::TallDual(_) => 2,
            RowKind::Header | RowKind::Actions | RowKind::Note(_) => 0,
        })
        .sum()
}

/// One line of the list: the instance's id (never shown as its identity: the selection is kept by
/// it), its name and its state in a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub id: String,
    pub name: String,
    pub state: String,
}

pub fn list_rows(snapshot: &DialogSnapshot, lang: Lang) -> Vec<ListRow> {
    snapshot
        .instances
        .iter()
        .map(|instance| ListRow {
            id: instance.status.id.clone(),
            name: instance.status.saved.name.clone(),
            state: instance_word(lang, &instance.status),
        })
        .collect()
}

/// The bottom line: the settings file and all instances, or that the settings are not read any
/// more (then that comes first: the rest is the last reading).
pub fn status_line(snapshot: &DialogSnapshot, lang: Lang) -> String {
    let statuses: Vec<Status> = snapshot
        .instances
        .iter()
        .map(|instance| instance.status.clone())
        .collect();
    let settings = match snapshot.controller {
        ControllerHealth::Reading => t(lang, Key::DialogReading),
        ControllerHealth::Ended => t(lang, Key::DialogControllerEnded),
        ControllerHealth::Live => settings_file_line(lang, &snapshot.settings),
    };
    // Nothing read yet, or never read: no count is made up ("no instance" would be a guess).
    if statuses.is_empty() && (snapshot.controller == ControllerHealth::Reading || !snapshot.loaded)
    {
        return settings;
    }
    let summary = summary_text(lang, &statuses);
    fill(
        lang,
        Key::DialogStatus,
        &[("settings", &settings), ("summary", &summary)],
    )
}

/// What the applied side is, for an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied<'a> {
    /// No server: nothing is applied.
    None,
    Starting,
    Stopping,
    /// Reported running, but the start reported is not the one recorded (review round 1: a report
    /// of an earlier start): not known now. Never the saved value, never "the same", never
    /// "different".
    Unknown,
    /// Reported running, and the very start recorded: what it was started with.
    Running(&'a Instance),
}

pub fn applied(instance: &InstanceSnapshot) -> Applied<'_> {
    match (&instance.status.snapshot.state, &instance.status.applied) {
        (ServerState::Running, AppliedSettings::Confirmed(applied)) => Applied::Running(applied),
        (ServerState::Running, _) => Applied::Unknown,
        (ServerState::Starting, _) => Applied::Starting,
        (ServerState::Stopping, _) => Applied::Stopping,
        (ServerState::Stopped | ServerState::Error(_), _) => Applied::None,
    }
}

/// The fields whose applied value differs from the saved one (as the manager compares them: a
/// target by name as Windows compares it, the Host names as a set).
pub fn differences(saved: &Instance, applied: &Instance) -> Vec<Key> {
    let mut keys = Vec::new();
    if saved.name != applied.name {
        keys.push(Key::FieldName);
    }
    if saved.description != applied.description {
        keys.push(Key::FieldDescription);
    }
    if !same_target(&saved.vault_path, &applied.vault_path) {
        keys.push(Key::FieldTargetVault);
    }
    if saved.listen_port != applied.listen_port {
        keys.push(Key::FieldListenPort);
    }
    if host_set(&saved.allow_hosts) != host_set(&applied.allow_hosts) {
        keys.push(Key::FieldAllowHosts);
    }
    keys
}

fn host_set(hosts: &[String]) -> Vec<String> {
    let mut set: Vec<String> = hosts.iter().map(|h| h.to_ascii_lowercase()).collect();
    set.sort();
    set.dedup();
    set
}

fn hosts_text(lang: Lang, hosts: &[String]) -> String {
    if hosts.is_empty() {
        t(lang, Key::ValueNone)
    } else {
        hosts.join(", ")
    }
}

fn description_text(lang: Lang, description: &Option<String>) -> String {
    description
        .clone()
        .unwrap_or_else(|| t(lang, Key::ValueNone))
}

/// The applied side of one dual row, given how to read a value from the applied settings.
fn applied_value(lang: Lang, applied: &Applied, value: impl Fn(&Instance) -> String) -> String {
    match applied {
        Applied::Running(instance) => value(instance),
        Applied::None => t(lang, Key::ValueNotRunning),
        Applied::Starting => t(lang, Key::ValueStarting),
        Applied::Stopping => t(lang, Key::ValueStopping),
        Applied::Unknown => t(lang, Key::ValueUnknown),
    }
}

/// The values of one page for one instance, in the order of its rows (`value_count`).
pub fn values(tab: Tab, instance: &InstanceSnapshot, lang: Lang) -> Vec<String> {
    let saved = &instance.status.saved;
    let applied = applied(instance);
    let side = |value: &dyn Fn(&Instance) -> String| applied_value(lang, &applied, value);
    match tab {
        Tab::General => {
            let applied_line = match &applied {
                Applied::Running(running) => {
                    let differ = differences(saved, running);
                    if differ.is_empty() {
                        t(lang, Key::AppliedSame)
                    } else {
                        let fields: Vec<String> =
                            differ.into_iter().map(|key| t(lang, key)).collect();
                        fill(
                            lang,
                            Key::AppliedDiffers,
                            &[("fields", &fields.join(&t(lang, Key::ListSeparator)))],
                        )
                    }
                }
                Applied::None => t(lang, Key::AppliedNone),
                Applied::Starting => t(lang, Key::AppliedStarting),
                Applied::Stopping => t(lang, Key::AppliedStopping),
                Applied::Unknown => t(lang, Key::ValueUnknown),
            };
            vec![
                saved.name.clone(),
                side(&|i| i.name.clone()),
                description_text(lang, &saved.description),
                side(&|i| description_text(lang, &i.description)),
                saved.vault_path.clone(),
                side(&|i| i.vault_path.clone()),
                saved.listen_port.to_string(),
                side(&|i| i.listen_port.to_string()),
                instance.status.id.clone(),
                t(
                    lang,
                    if saved.server_autostart {
                        Key::ValueYes
                    } else {
                        Key::ValueNo
                    },
                ),
                instance_word(lang, &instance.status),
                applied_line,
                instance_note(lang, &instance.status),
            ]
        }
        Tab::Access => {
            let difference = match &applied {
                Applied::Running(running) => {
                    if host_set(&saved.allow_hosts) == host_set(&running.allow_hosts) {
                        t(lang, Key::HostsSame)
                    } else {
                        t(lang, Key::HostsDiffer)
                    }
                }
                Applied::None => t(lang, Key::AppliedNone),
                Applied::Starting => t(lang, Key::ValueStarting),
                Applied::Stopping => t(lang, Key::ValueStopping),
                Applied::Unknown => t(lang, Key::ValueUnknown),
            };
            let refusal = match &instance.status.snapshot.vault {
                VaultStatus::Refused(code) => fill(lang, Key::RefusalCode, &[("code", code)]),
                VaultStatus::Unknown => t(lang, Key::ValueNone),
            };
            // With no status of the selection (`admin_values` and `generation_values` put the
            // current one in): never a comparison.
            let [running, check] = generation_values(
                instance,
                &AdminView::default(),
                &instance.status.id,
                &saved.vault_path,
                0,
                0,
                lang,
            );
            vec![
                hosts_text(lang, &saved.allow_hosts),
                side(&|i| hosts_text(lang, &i.allow_hosts)),
                difference,
                // Never derived from anything: not known in this dialog (Slice 2C-5/2C-6).
                t(lang, Key::ValuePublicationUnknown),
                refusal,
                saved.vault_path.clone(),
                t(lang, Key::ValueUnknown),
                t(lang, Key::ValueUnknown),
                t(lang, Key::ValueNone),
                running,
                check,
            ]
        }
        Tab::Connect => {
            // The address the server reported while it runs (as the menu shows it), else none.
            let running_port = match (
                &instance.status.snapshot.state,
                instance.status.snapshot.port,
            ) {
                (ServerState::Running, Some(port)) => Some(port),
                _ => None,
            };
            let running = match (&applied, running_port) {
                (Applied::Running(_), Some(port)) => endpoint(port),
                (Applied::Running(_), None) => t(lang, Key::ValueUnknown),
                _ => applied_value(lang, &applied, |_| String::new()),
            };
            let state = match (&applied, running_port) {
                (Applied::Running(_), Some(port)) if port == saved.listen_port => {
                    t(lang, Key::ConnectSame)
                }
                (Applied::Running(_), Some(_)) => t(lang, Key::ConnectDiffers),
                (Applied::Running(_), None) | (Applied::Unknown, _) => t(lang, Key::ValueUnknown),
                (Applied::None, _) => t(lang, Key::AppliedNone),
                (Applied::Starting, _) => t(lang, Key::AppliedStarting),
                (Applied::Stopping, _) => t(lang, Key::AppliedStopping),
            };
            vec![
                saved.endpoint(),
                running,
                instance.status.id.clone(),
                state,
                crate::view::instance_word(lang, &instance.status),
                t(lang, Key::ValuePublicationUnknown),
                t(lang, Key::ValueUnknown),
                t(lang, Key::TokenUnverified),
            ]
        }
    }
}

pub fn connect_endpoint(instance: &InstanceSnapshot) -> Option<String> {
    match applied(instance) {
        Applied::Running(_) => instance.status.snapshot.port.map(endpoint),
        Applied::None => Some(instance.status.saved.endpoint()),
        Applied::Unknown | Applied::Starting | Applied::Stopping => None,
    }
}

/// Which row is selected after the list changed: the same instance (by its id, never by its row,
/// its name or its place) if it is still listed; else, when one was selected, the row that is now
/// where it was (or the last); else the first; none in an empty list.
pub fn reselect(
    previous: Option<&str>,
    previous_row: Option<usize>,
    ids: &[&str],
) -> Option<usize> {
    if ids.is_empty() {
        return None;
    }
    if let Some(id) = previous {
        if let Some(at) = ids.iter().position(|candidate| *candidate == id) {
            return Some(at);
        }
        return Some(previous_row.unwrap_or(0).min(ids.len() - 1));
    }
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog_layout::{self, page_height};
    use crate::manager::{applied_settings, Hold, Previous};
    use crate::state::{ErrorKind, LaunchId, RunningGeneration, Snapshot};

    const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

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

    fn status(saved: Instance, state: ServerState, port: Option<u16>) -> Status {
        Status {
            id: saved.id.clone(),
            saved,
            snapshot: Snapshot {
                state,
                port,
                ..Snapshot::initial()
            },
            hold: None,
            deletion_block: None,
            regeneration: None,
            applied: AppliedSettings::NotRunning,
            restart_needed: false,
            hosts_changed: false,
            previous: Previous::Ended,
            incarnation: 1,
        }
    }

    const LAUNCH: LaunchId = LaunchId {
        incarnation: 1,
        number: 1,
    };

    #[test]
    fn deletion_notices_in_both_languages_preserve_the_distinction_between_saved_and_complete() {
        use crate::controller::{DeleteOutcome, DeleteReport};
        use crate::deletions::RecordOutcome;

        let mut shot = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        shot.deletion = Some(DeleteReport {
            request: crate::admin::AdminRequest {
                id: 1,
                origin: 1,
                op: crate::admin::AdminOp::Forget,
                instance_id: A.into(),
                vault_path: None,
            },
            outcome: DeleteOutcome::IntentClear(RecordOutcome::Unknown),
        });
        for lang in [Lang::Ja, Lang::En] {
            let rendered = |key| Some(fill(lang, key, &[("id", A)]));
            shot.deletion.as_mut().unwrap().outcome =
                DeleteOutcome::IntentClear(RecordOutcome::Unknown);
            assert_eq!(
                deletion_notice(&shot, lang),
                rendered(Key::DeleteClearUnconfirmed)
            );
            shot.deletion.as_mut().unwrap().outcome = DeleteOutcome::Unknown;
            assert_eq!(deletion_notice(&shot, lang), rendered(Key::DeleteUnknown));
            shot.deletion.as_mut().unwrap().outcome = DeleteOutcome::Done;
            assert_eq!(deletion_notice(&shot, lang), rendered(Key::DeleteDone));
        }
    }

    #[test]
    fn orphan_recovery_notice_identifies_one_id_and_never_calls_it_a_saved_instance() {
        let mut shot = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        shot.orphan_ids = vec![A.into(), B.into()];
        for lang in [Lang::Ja, Lang::En] {
            let notice = orphan_notice(&shot, lang).unwrap();
            assert!(notice.contains(A));
            assert!(notice.contains(if lang == Lang::Ja {
                "保存済みInstanceではありません"
            } else {
                "not a saved instance"
            }));
        }
        shot.orphan_ids.remove(0);
        assert_eq!(
            shot.instances.len(),
            0,
            "orphan IDs never become editable instance rows"
        );
        assert!(orphan_notice(&shot, Lang::En).unwrap().contains(B));
    }

    #[test]
    fn orphan_recovery_unknown_intent_state_is_not_reported_as_retained_or_cleared() {
        use crate::controller::{OrphanRecoveryOutcome as Outcome, OrphanRecoveryReport};
        use crate::deletions::RecordOutcome;

        let mut shot = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        shot.orphan_ids = vec![A.into()];
        shot.orphan_recovery = Some(OrphanRecoveryReport {
            origin: 1,
            instance_id: A.into(),
            outcome: Outcome::Intent(RecordOutcome::Failed),
        });
        for lang in [Lang::Ja, Lang::En] {
            let retained = orphan_notice(&shot, lang).unwrap();
            assert!(retained.contains(if lang == Lang::Ja {
                "保持"
            } else {
                "remains"
            }));

            for outcome in [
                Outcome::Unknown,
                Outcome::Intent(RecordOutcome::Unknown),
                Outcome::Intent(RecordOutcome::Unavailable),
            ] {
                shot.orphan_recovery.as_mut().unwrap().outcome = outcome;
                let unknown = orphan_notice(&shot, lang).unwrap();
                assert_eq!(
                    unknown,
                    fill(lang, Key::OrphanStateUnconfirmed, &[("id", A)])
                );
                assert!(!unknown.contains(if lang == Lang::Ja {
                    "Intentは保持"
                } else {
                    "intent remains"
                }));
                assert!(!unknown.contains(if lang == Lang::Ja {
                    "復旧しました"
                } else {
                    "was recovered"
                }));
            }
        }
    }

    #[test]
    fn orphan_recovery_click_target_does_not_follow_a_later_summary_update() {
        let mut shot = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        shot.orphan_ids = vec![A.into(), B.into()];
        let clicked_target = displayed_orphan_target(&shot).unwrap().to_owned();
        assert_eq!(clicked_target, A);
        assert!(orphan_recovery_target_matches(&shot, &clicked_target));
        shot.orphan_ids.remove(0); // A disappeared before the queued click event was handled.
        assert_eq!(displayed_orphan_target(&shot), Some(B));
        assert!(!orphan_recovery_target_matches(&shot, &clicked_target));
        assert!(
            orphan_recovery_target_matches(&shot, B),
            "a new explicit B action is valid"
        );
        shot.orphan_ids.clear(); // The displayed target was invalidated.
        assert_eq!(displayed_orphan_target(&shot), None);
        assert!(!orphan_recovery_target_matches(&shot, &clicked_target));
        shot.orphan_ids = vec![A.into()];
        shot.orphan_recovery_busy = true;
        assert_eq!(displayed_orphan_target(&shot), None);
    }

    #[test]
    fn access_publication_states_are_only_from_the_correlated_status() {
        let target = r"C:\Vaults\Alpha.sqlite3";
        let mut view = AdminView {
            instance_id: Some(A.into()),
            target: Some(target.into()),
            revision: Some(7),
            selection_epoch: Some(3),
            ..AdminView::default()
        };
        assert_eq!(
            admin_values(&view, A, target, 7, 3, Lang::En)[0],
            t(Lang::En, Key::AdminUnchecked)
        );
        view.state = ApprovalView::Checking;
        assert_eq!(
            admin_values(&view, A, target, 7, 3, Lang::Ja)[0],
            t(Lang::Ja, Key::AdminChecking)
        );
        for (relation, key) in [
            (Relation::None, Key::AdminNone),
            (Relation::ThisTarget, Key::AdminThisTarget),
            (Relation::OtherTarget, Key::AdminOtherTarget),
            (Relation::TargetUnverified, Key::AdminTargetUnverified),
        ] {
            view.state = ApprovalView::Known(StatusReport {
                approval: relation,
                generation: Some(B.into()),
                mode: None,
                target: TargetState::Present,
            });
            let shown = admin_values(&view, A, target, 7, 3, Lang::En);
            assert_eq!(shown[0], t(Lang::En, key));
            assert_eq!(shown[2], B);
        }
        for (state, key) in [
            (TargetState::Missing, Key::AdminTargetMissing),
            (TargetState::Unavailable, Key::AdminTargetUnavailable),
            (TargetState::Unsupported, Key::AdminTargetUnsupported),
        ] {
            view.state = ApprovalView::Known(StatusReport {
                approval: Relation::TargetUnverified,
                generation: Some(B.into()),
                mode: None,
                target: state,
            });
            assert_eq!(
                admin_values(&view, A, target, 7, 3, Lang::Ja)[1],
                t(Lang::Ja, key)
            );
        }
        view.state = ApprovalView::Failed("ledger_busy".into());
        assert!(admin_values(&view, A, target, 7, 3, Lang::En)[0]
            .starts_with(&t(Lang::En, Key::AdminStatusFailed)));
        view.state = ApprovalView::Unknown;
        assert_eq!(
            admin_values(&view, A, target, 7, 3, Lang::En)[0],
            t(Lang::En, Key::AdminStatusUnknown)
        );
        view.state = ApprovalView::Known(StatusReport {
            approval: Relation::ThisTarget,
            generation: Some(B.into()),
            mode: None,
            target: TargetState::Present,
        });
        for (id, path, revision, epoch) in [
            (B, target, 7, 3),
            (A, r"C:\Vaults\Beta.sqlite3", 7, 3),
            (A, target, 8, 3),
            (A, target, 7, 4),
        ] {
            assert_eq!(
                admin_values(&view, id, path, revision, epoch, Lang::En)[0],
                t(Lang::En, Key::AdminUnchecked)
            );
        }
    }

    #[test]
    fn a_later_status_does_not_erase_an_unknown_or_partial_change_result() {
        let target = r"C:\Vaults\Alpha.sqlite3";
        let request = crate::admin::AdminRequest {
            id: 9,
            origin: 2,
            op: crate::admin::AdminOp::Withdraw,
            instance_id: A.into(),
            vault_path: None,
        };
        let mut view = AdminView {
            instance_id: Some(A.into()),
            target: Some(target.into()),
            revision: Some(7),
            selection_epoch: Some(3),
            state: ApprovalView::Known(StatusReport {
                approval: Relation::None,
                generation: None,
                mode: None,
                target: TargetState::Present,
            }),
            last: Some(AdminReport {
                request: request.clone(),
                outcome: AdminOutcome::Unknown(crate::admin::Unknown::TimedOut),
            }),
            ..AdminView::default()
        };
        let shown = admin_values(&view, A, target, 7, 3, Lang::En);
        assert_eq!(shown[0], t(Lang::En, Key::AdminNone));
        assert_eq!(shown[2], t(Lang::En, Key::ValueNone));
        assert_eq!(shown[3], t(Lang::En, Key::AdminResultUnknown));
        view.last = Some(AdminReport {
            request: request.clone(),
            outcome: AdminOutcome::Answered(AdminResult::Partial {
                code: "credentials_unknown".into(),
                effects: crate::admin::Effects {
                    approval: crate::admin::ApprovalEffect::Removed,
                    credentials: Some(crate::admin::CredentialEffect::Unknown),
                    instance_dir: None,
                },
            }),
        });
        let last = &admin_values(&view, A, target, 7, 3, Lang::Ja)[3];
        assert!(last.contains(&t(Lang::Ja, Key::AdminResultPartial)));
        assert!(last.contains(&t(Lang::Ja, Key::AdminCredentialsUnknown)));
        // Review round 2 (R2-03): a later attempt that changed nothing is shown beside the
        // important result, never instead of it; another instance's attempt is not shown.
        let mut later = request.clone();
        later.id = 10;
        view.attempt = Some(AdminReport {
            request: later.clone(),
            outcome: AdminOutcome::NotStarted(crate::admin::NotStarted::SettingsChanged),
        });
        for lang in [Lang::En, Lang::Ja] {
            let last = &admin_values(&view, A, target, 7, 3, lang)[3];
            assert!(last.contains(&t(lang, Key::AdminResultPartial)), "{last}");
            assert!(last.contains(&fill(
                lang,
                Key::AdminResultLatestAttempt,
                &[("result", &t(lang, Key::AdminResultNotStarted))],
            )));
        }
        later.instance_id = "another".into();
        view.attempt.as_mut().unwrap().request = later;
        let last = &admin_values(&view, A, target, 7, 3, Lang::En)[3];
        assert!(!last.contains(&t(Lang::En, Key::AdminResultNotStarted)));
    }

    // --- Slice 2C-6B: the running server's generation against the current status.

    const G_OLD: &str = "a3bb189e-8bf9-4888-9912-ace4e6543002";

    /// The selection's view (A, its saved target, revision 7, epoch 3) with this status.
    fn view_with(state: ApprovalView, target: &str) -> AdminView {
        AdminView {
            instance_id: Some(A.into()),
            target: Some(target.into()),
            revision: Some(7),
            selection_epoch: Some(3),
            state,
            ..AdminView::default()
        }
    }

    fn known(approval: Relation, generation: Option<&str>) -> ApprovalView {
        ApprovalView::Known(StatusReport {
            approval,
            generation: generation.map(str::to_owned),
            mode: None,
            target: TargetState::Present,
        })
    }

    /// A running server of the recorded start (`LAUNCH`) whose child said `generation` (for the
    /// start `said_for`), started with `applied`.
    fn running_with(
        saved: &Instance,
        applied: &Instance,
        said: Option<(&str, LaunchId)>,
    ) -> InstanceSnapshot {
        let mut shot = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(applied.clone()),
        );
        shot.instances[0].status.snapshot.generation = match said {
            Some((generation, launch)) => RunningGeneration::Confirmed {
                launch,
                generation: generation.into(),
            },
            None => RunningGeneration::Unverified(LAUNCH),
        };
        shot.instances.remove(0)
    }

    #[test]
    fn the_generation_check_compares_only_a_confirmed_generation_with_the_current_status() {
        let alpha = instance(A, "Alpha", 8765);
        let target = alpha.vault_path.clone();
        let check = |instance: &InstanceSnapshot, view: &AdminView| {
            generation_check(instance, view, A, &target, 7, 3)
        };
        let confirmed = running_with(&alpha, &alpha, Some((B, LAUNCH)));
        assert_eq!(running_generation(&confirmed), Some(B));
        for relation in [
            Relation::ThisTarget,
            Relation::OtherTarget,
            Relation::TargetUnverified,
        ] {
            assert_eq!(
                check(&confirmed, &view_with(known(relation, Some(B)), &target)),
                GenerationCheck::Match,
                "{relation:?}"
            );
            assert_eq!(
                check(
                    &confirmed,
                    &view_with(known(relation, Some(G_OLD)), &target)
                ),
                GenerationCheck::Mismatch,
                "{relation:?}"
            );
            // A status with an approval and no generation proves nothing.
            assert_eq!(
                check(&confirmed, &view_with(known(relation, None), &target)),
                GenerationCheck::Unverified,
                "{relation:?}"
            );
        }
        assert_eq!(
            check(&confirmed, &view_with(known(Relation::None, None), &target)),
            GenerationCheck::NoApproval
        );
        // No status of the selection now: unchecked, checking, failed, unknown.
        for state in [
            ApprovalView::Unchecked,
            ApprovalView::Checking,
            ApprovalView::Failed("x".into()),
            ApprovalView::Unknown,
        ] {
            assert_eq!(
                check(&confirmed, &view_with(state.clone(), &target)),
                GenerationCheck::Unverified,
                "{state:?}"
            );
        }
        // A status of another instance, target, revision or selection epoch is never compared.
        let good = view_with(known(Relation::ThisTarget, Some(B)), &target);
        for (id, path, revision, epoch) in [
            (
                "7d444840-9dc0-41e1-9bdd-0e7f0b5b7d3a",
                target.as_str(),
                7,
                3,
            ),
            (A, r"C:\Vaults\Other.sqlite3", 7, 3),
            (A, target.as_str(), 8, 3),
            (A, target.as_str(), 7, 4),
        ] {
            assert_eq!(
                generation_check(&confirmed, &good, id, path, revision, epoch),
                GenerationCheck::Unverified,
                "{id} {path} {revision} {epoch}"
            );
        }
        // The running generation unverified (no notice, an invalid one, one not yet come).
        let unverified = running_with(&alpha, &alpha, None);
        assert_eq!(running_generation(&unverified), None);
        assert_eq!(check(&unverified, &good), GenerationCheck::Unverified);
        // ... but a status that says there is no approval is said as such.
        assert_eq!(
            check(
                &unverified,
                &view_with(known(Relation::None, None), &target)
            ),
            GenerationCheck::NoApproval
        );
    }

    #[test]
    fn a_generation_of_another_start_or_of_a_server_not_known_running_is_never_compared() {
        let alpha = instance(A, "Alpha", 8765);
        let target = alpha.vault_path.clone();
        let good = view_with(known(Relation::ThisTarget, Some(B)), &target);
        // Said by an earlier start's child (a late notice, a restart): never this start's.
        let earlier = LaunchId {
            incarnation: 1,
            number: 0,
        };
        let stale = running_with(&alpha, &alpha, Some((B, earlier)));
        assert_eq!(running_generation(&stale), None);
        assert_eq!(
            generation_check(&stale, &good, A, &target, 7, 3),
            GenerationCheck::Unverified
        );
        // Another incarnation's start with the same number: not this one either.
        let other = LaunchId {
            incarnation: 2,
            number: 1,
        };
        let stale = running_with(&alpha, &alpha, Some((B, other)));
        assert_eq!(running_generation(&stale), None);
        // The report names a start the record is not of (applied unconfirmed): nothing compared.
        let mut unconfirmed = running_with(&alpha, &alpha, Some((B, LAUNCH)));
        unconfirmed.status.applied = AppliedSettings::Unconfirmed;
        assert_eq!(running_generation(&unconfirmed), None);
        assert_eq!(
            generation_check(&unconfirmed, &good, A, &target, 7, 3),
            GenerationCheck::Unverified
        );
        // Starting or stopping: a child exists, nothing is compared; stopped or failed: not running.
        for (state, expected) in [
            (ServerState::Starting, GenerationCheck::Unverified),
            (ServerState::Stopping, GenerationCheck::Unverified),
            (ServerState::Stopped, GenerationCheck::NotRunning),
            (
                ServerState::Error(ErrorKind::CrashLoop),
                GenerationCheck::NotRunning,
            ),
        ] {
            let mut shot = running_with(&alpha, &alpha, Some((B, LAUNCH)));
            shot.status.snapshot.state = state.clone();
            assert_eq!(running_generation(&shot), None, "{state:?}");
            assert_eq!(
                generation_check(&shot, &good, A, &target, 7, 3),
                expected,
                "{state:?}"
            );
        }
        // No child at all.
        let mut gone = running_with(&alpha, &alpha, Some((B, LAUNCH)));
        gone.status.snapshot.launch = None;
        gone.status.snapshot.generation = RunningGeneration::None;
        assert_eq!(
            generation_check(&gone, &good, A, &target, 7, 3),
            GenerationCheck::NotRunning
        );
    }

    #[test]
    fn the_generation_rows_say_each_state_in_both_languages_and_name_another_applied_target() {
        let alpha = instance(A, "Alpha", 8765);
        let target = alpha.vault_path.clone();
        let confirmed = running_with(&alpha, &alpha, Some((B, LAUNCH)));
        let rows = |instance: &InstanceSnapshot, view: &AdminView, lang| {
            generation_values(instance, view, A, &target, 7, 3, lang)
        };
        for lang in [Lang::Ja, Lang::En] {
            let matched = rows(
                &confirmed,
                &view_with(known(Relation::ThisTarget, Some(B)), &target),
                lang,
            );
            assert_eq!(matched, [B.to_owned(), t(lang, Key::GenerationMatch)]);
            let mismatch = rows(
                &confirmed,
                &view_with(known(Relation::ThisTarget, Some(G_OLD)), &target),
                lang,
            );
            assert_eq!(mismatch, [B.to_owned(), t(lang, Key::GenerationMismatch)]);
            let none = rows(
                &confirmed,
                &view_with(known(Relation::None, None), &target),
                lang,
            );
            assert_eq!(none[1], t(lang, Key::GenerationNoApproval));
            let unverified = rows(
                &running_with(&alpha, &alpha, None),
                &view_with(known(Relation::ThisTarget, Some(B)), &target),
                lang,
            );
            assert_eq!(
                unverified,
                [
                    t(lang, Key::GenerationUnverified),
                    t(lang, Key::GenerationUnverified)
                ]
            );
            let mut stopped = confirmed.clone();
            stopped.status.snapshot.state = ServerState::Stopped;
            assert_eq!(
                rows(&stopped, &AdminView::default(), lang),
                [
                    t(lang, Key::GenerationNotRunning),
                    t(lang, Key::GenerationNotRunning)
                ]
            );
            // The page's own values (no current status): never a comparison.
            let access = values(Tab::Access, &confirmed, lang);
            assert_eq!(access.len(), value_count(rows_of_access()));
            assert_eq!(access[9], B);
            assert_eq!(access[10], t(lang, Key::GenerationUnverified));
        }
        // Started for another target than the saved one: the comparison says so; the status (and
        // its relation) is the saved target's.
        let mut started = alpha.clone();
        started.vault_path = r"C:\Vaults\Old.sqlite3".into();
        let moved = running_with(&alpha, &started, Some((B, LAUNCH)));
        for lang in [Lang::Ja, Lang::En] {
            let shown = rows(
                &moved,
                &view_with(known(Relation::OtherTarget, Some(B)), &target),
                lang,
            );
            assert_eq!(shown[0], B);
            assert!(
                shown[1].starts_with(&t(lang, Key::GenerationMatch)),
                "{}",
                shown[1]
            );
            assert!(shown[1].contains(&fill(
                lang,
                Key::GenerationAppliedTarget,
                &[("target", r"C:\Vaults\Old.sqlite3")],
            )));
        }
        // The same target written differently is the same target.
        let mut same = alpha.clone();
        same.vault_path = target.to_uppercase();
        let shown = rows(
            &running_with(&alpha, &same, Some((B, LAUNCH))),
            &view_with(known(Relation::ThisTarget, Some(B)), &target),
            Lang::En,
        );
        assert_eq!(shown[1], t(Lang::En, Key::GenerationMatch));
    }

    fn rows_of_access() -> &'static [Row] {
        rows(Tab::Access)
    }

    /// One instance whose last committed start was given `applied` (`None`: no record), and whose
    /// report names that start: what runs is decided by the manager's own rule.
    fn one(mut status: Status, applied: Option<Instance>) -> DialogSnapshot {
        status.snapshot.launch = Some(LAUNCH);
        let record = applied.map(|settings| (LAUNCH, settings));
        status.applied = applied_settings(&status.snapshot, record.as_ref());
        snapshot(
            vec![status],
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        )
    }

    #[test]
    fn every_page_has_one_value_per_value_slot_in_both_languages_and_fits_the_minimum_size() {
        let saved = instance(A, "Alpha", 8765);
        let cases = [
            one(
                status(saved.clone(), ServerState::Running, Some(8765)),
                Some(saved.clone()),
            ),
            one(
                status(saved.clone(), ServerState::Stopped, None),
                Some(saved.clone()),
            ),
            one(status(saved.clone(), ServerState::Starting, None), None),
            one(status(saved.clone(), ServerState::Stopping, None), None),
            one(
                status(saved.clone(), ServerState::Running, Some(8765)),
                None,
            ),
        ];
        for lang in [Lang::Ja, Lang::En] {
            for case in &cases {
                for (tab, _) in TABS {
                    let shown = values(tab, &case.instances[0], lang);
                    assert_eq!(shown.len(), value_count(rows(tab)), "{tab:?}");
                    assert!(shown.iter().all(|v| !v.is_empty()), "{tab:?}: {shown:?}");
                }
            }
        }
        // Every page's rows fit the page area of the minimum dialog at every DPI.
        for dpi in [96, 120, 144, 192] {
            let line = dialog_layout::scale(16, dpi);
            let (width, height) = dialog_layout::min_client(dpi);
            let frame = dialog_layout::frame(width, height, dpi, line);
            let header = line + dialog_layout::scale(14, dpi);
            let border = dialog_layout::scale(4, dpi);
            let available = frame.tab.h - header - border;
            for (tab, _) in TABS {
                let kinds: Vec<RowKind> = rows(tab).iter().map(|r| r.kind).collect();
                assert!(page_height(dpi, line, &kinds) <= available, "{tab:?}");
            }
        }
    }

    #[test]
    fn saved_and_applied_are_two_columns_and_a_saved_value_is_never_shown_as_applied() {
        // Running with the settings it was started with, then the file changes its port and name.
        let started = instance(A, "Alpha", 8765);
        let mut saved = started.clone();
        saved.listen_port = 9100;
        saved.name = "Alpha 2".into();
        saved.allow_hosts = vec!["mcp.example:443".into()];
        let shot = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(started.clone()),
        );
        let general = values(Tab::General, &shot.instances[0], Lang::En);
        assert_eq!(&general[0..2], ["Alpha 2", "Alpha"]);
        assert_eq!(&general[6..8], ["9100", "8765"]);
        assert_eq!(
            general[11],
            "Differs from the saved configuration (restart to apply): Instance name, Listen port, Allowed Host headers"
        );
        let access = values(Tab::Access, &shot.instances[0], Lang::En);
        assert_eq!(&access[0..2], ["mcp.example:443", "(none)"]);
        assert_eq!(
            access[2],
            "Differs from the saved configuration. The previous permissions remain effective until restart."
        );
        let connect = values(Tab::Connect, &shot.instances[0], Lang::En);
        assert_eq!(
            &connect[0..2],
            ["http://127.0.0.1:9100/mcp", "http://127.0.0.1:8765/mcp"]
        );
        assert_eq!(
            connect_endpoint(&shot.instances[0]).as_deref(),
            Some("http://127.0.0.1:8765/mcp")
        );
        assert_eq!(
            connect[3],
            "Listening on another endpoint than the saved one (restart to apply)"
        );
        // The same, with the saved settings in effect.
        let same = one(
            status(started.clone(), ServerState::Running, Some(8765)),
            Some(started.clone()),
        );
        let general = values(Tab::General, &same.instances[0], Lang::Ja);
        assert_eq!(general[11], "保存済みの設定で稼働中です");
        // Host names differing only in case and order are the same set (as the server matches them).
        let mut a = started.clone();
        a.allow_hosts = vec!["B.example:1".into(), "a.example:2".into()];
        let mut b = started.clone();
        b.allow_hosts = vec!["a.example:2".into(), "b.example:1".into()];
        assert!(differences(&a, &b).is_empty());
        // A target named differently but the same to Windows is not a difference.
        let mut c = started.clone();
        c.vault_path = c.vault_path.to_uppercase().replace('\\', "/");
        assert!(differences(&started, &c).is_empty());
    }

    #[test]
    fn with_no_running_server_nothing_is_shown_as_applied() {
        let saved = instance(A, "Alpha", 8765);
        // The manager still records the last start after the server stopped: never shown then.
        for state in [
            ServerState::Stopped,
            ServerState::Error(ErrorKind::PortInUse),
            ServerState::Error(ErrorKind::Crashed {
                exit: Some(1),
                will_restart: true,
            }),
        ] {
            let shot = one(
                status(saved.clone(), state.clone(), None),
                Some(saved.clone()),
            );
            assert_eq!(
                shot.instances[0].status.applied,
                AppliedSettings::NotRunning,
                "{state:?}"
            );
            let general = values(Tab::General, &shot.instances[0], Lang::En);
            for applied in [&general[1], &general[3], &general[5], &general[7]] {
                assert_eq!(applied, "No server is running", "{state:?}");
            }
            assert_eq!(general[11], "Not running, so no configuration is applied");
            let connect = values(Tab::Connect, &shot.instances[0], Lang::En);
            assert_eq!(connect[1], "No server is running");
        }
        // Starting and stopping: not known / not shown, even with a record of an earlier start.
        let starting = one(
            status(saved.clone(), ServerState::Starting, None),
            Some(saved.clone()),
        );
        assert_eq!(
            starting.instances[0].status.applied,
            AppliedSettings::Unconfirmed
        );
        let general = values(Tab::General, &starting.instances[0], Lang::En);
        assert_eq!(general[1], "Not known while the server is starting");
        let stopping = one(
            status(saved.clone(), ServerState::Stopping, None),
            Some(saved.clone()),
        );
        assert_eq!(
            values(Tab::General, &stopping.instances[0], Lang::En)[1],
            "Not shown while the server is stopping"
        );
        // Running with no record (not expected): not known, never the saved value.
        let unknown = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            None,
        );
        let general = values(Tab::General, &unknown.instances[0], Lang::En);
        assert_eq!(general[1], "Not known");
        assert_ne!(general[1], general[0]);
    }

    #[test]
    fn a_held_or_removed_instance_says_so_with_the_menus_words() {
        let saved = instance(B, "Beta", 8766);
        let mut held = status(saved.clone(), ServerState::Stopped, None);
        held.hold = Some(Hold::TargetChanged);
        let shot = one(held, None);
        let general = values(Tab::General, &shot.instances[0], Lang::Ja);
        assert_eq!(general[10], "要確認（Target変更）");
        assert!(general[12].starts_with("Target変更"), "{}", general[12]);
        assert_eq!(list_rows(&shot, Lang::Ja)[0].state, "要確認（Target変更）");
        let mut removed = status(saved, ServerState::Stopped, None);
        removed.hold = Some(Hold::Removed);
        let shot = one(removed, None);
        assert_eq!(list_rows(&shot, Lang::En)[0].state, "Removed");
    }

    #[test]
    fn the_status_line_says_when_the_settings_are_not_read_any_more() {
        let saved = instance(A, "Alpha", 8765);
        let mut shot = one(status(saved, ServerState::Running, Some(8765)), None);
        assert_eq!(
            status_line(&shot, Lang::En),
            "Configuration file: Loaded / 1 running / 1 configured"
        );
        shot.controller = ControllerHealth::Ended;
        let line = status_line(&shot, Lang::En);
        assert!(
            line.starts_with("Configuration processing has stopped."),
            "{line}"
        );
        assert!(
            !line.contains("Loaded"),
            "the last reading is not shown as current: {line}"
        );
        shot.controller = ControllerHealth::Reading;
        assert!(status_line(&shot, Lang::Ja).starts_with("設定ファイルを読み込み中"));
        shot.controller = ControllerHealth::Live;
        shot.settings = SettingsNote::Invalid {
            code: "settings_invalid_json".into(),
            kept: true,
        };
        assert!(status_line(&shot, Lang::En).starts_with("Configuration file: Invalid"));
        let empty = snapshot(
            Vec::new(),
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        assert!(list_rows(&empty, Lang::En).is_empty());
        assert_eq!(
            status_line(&empty, Lang::En),
            "Configuration file: Loaded / MCP instances: none (add them in the settings dialog)"
        );
    }

    /// The dialog takes a confirmed record as applied only while the report says running: whatever
    /// it is handed (a second guard behind the manager's own rule).
    #[test]
    fn a_confirmed_record_counts_only_while_the_server_is_reported_running() {
        let saved = instance(A, "Alpha", 8765);
        for (state, expected) in [
            (ServerState::Starting, Key::ValueStarting),
            (ServerState::Stopping, Key::ValueStopping),
            (ServerState::Stopped, Key::ValueNotRunning),
            (
                ServerState::Error(ErrorKind::PortInUse),
                Key::ValueNotRunning,
            ),
        ] {
            let mut s = status(saved.clone(), state.clone(), None);
            s.applied = AppliedSettings::Confirmed(saved.clone());
            let shot = snapshot(vec![s], SettingsNote::InForce, ControllerHealth::Live, true);
            assert!(
                !matches!(applied(&shot.instances[0]), Applied::Running(_)),
                "{state:?}"
            );
            let general = values(Tab::General, &shot.instances[0], Lang::En);
            assert_eq!(general[1], t(Lang::En, expected), "{state:?}");
        }
    }

    /// Review round 1 (S2C3-07): "being read", "could not be read" and "read, no instance" are
    /// three things, never one empty list.
    #[test]
    fn an_empty_list_says_whether_the_file_is_being_read_could_not_be_read_or_names_none() {
        let empty =
            |controller, loaded, settings| snapshot(Vec::new(), settings, controller, loaded);
        let reading = empty(ControllerHealth::Reading, false, SettingsNote::InForce);
        assert_eq!(
            empty_text(&reading, Lang::En),
            "Reading the configuration file…"
        );
        assert_eq!(
            status_line(&reading, Lang::En),
            "Reading the configuration file…"
        );
        let ended = empty(ControllerHealth::Ended, false, SettingsNote::InForce);
        assert_eq!(
            empty_text(&ended, Lang::En),
            "The configuration file could not be read, so no instance can be shown."
        );
        assert!(!status_line(&ended, Lang::En).contains("none"));
        let invalid = empty(
            ControllerHealth::Live,
            false,
            SettingsNote::Invalid {
                code: "settings_invalid_json".into(),
                kept: false,
            },
        );
        assert_eq!(
            empty_text(&invalid, Lang::Ja),
            t(Lang::Ja, Key::DialogNotRead)
        );
        let none = empty(ControllerHealth::Live, true, SettingsNote::InForce);
        assert_eq!(empty_text(&none, Lang::En), t(Lang::En, Key::NoInstances));
        assert!(status_line(&none, Lang::En).ends_with(&t(Lang::En, Key::NoInstances)));
        // Read before, then the thread ended: still "no instance", from the last reading.
        let ended_after = empty(ControllerHealth::Ended, true, SettingsNote::InForce);
        assert_eq!(
            empty_text(&ended_after, Lang::En),
            t(Lang::En, Key::NoInstances)
        );
        // With instances, the page asks for a selection.
        let saved = instance(A, "Alpha", 8765);
        let one_listed = one(status(saved, ServerState::Stopped, None), None);
        assert_eq!(
            empty_text(&one_listed, Lang::En),
            t(Lang::En, Key::DialogNoSelection)
        );
        // The notes are at least three lines (the English Host header note needs them).
        for (tab, _) in TABS {
            for row in rows(tab) {
                if let RowKind::Note(lines) = row.kind {
                    assert!(lines >= NOTE_LINES, "{tab:?}");
                }
            }
        }
    }

    #[test]
    fn the_publication_approval_is_never_inferred() {
        let saved = instance(A, "Alpha", 8765);
        // Running, stopped, refused: the approval line is the same "not available" each time; the
        // only fact shown is the server's own refusal, as its code.
        let running = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(saved.clone()),
        );
        let mut refused = status(
            saved.clone(),
            ServerState::Error(ErrorKind::VaultRefused("vault_publication_pending".into())),
            None,
        );
        refused.snapshot.vault = VaultStatus::Refused("vault_publication_pending".into());
        let refused = one(refused, None);
        for shot in [&running, &refused] {
            for lang in [Lang::Ja, Lang::En] {
                let access = values(Tab::Access, &shot.instances[0], lang);
                assert_eq!(access[3], t(lang, Key::ValuePublicationUnknown));
                for value in &access {
                    let lower = value.to_lowercase();
                    assert!(
                        !lower.contains("approved") && !value.contains("承認済"),
                        "{value}"
                    );
                }
            }
        }
        assert_eq!(
            values(Tab::Access, &running.instances[0], Lang::En)[4],
            "(none)"
        );
        assert_eq!(
            values(Tab::Access, &refused.instances[0], Lang::En)[4],
            "vault_publication_pending (the server refused to start)"
        );
        // Allowed hosts are explained as Host headers, never as client addresses.
        let note = t(Lang::En, Key::NoteAllowHostsMeaning);
        assert!(note.contains("Host header") && note.contains("not a list of allowed client IP"));
    }

    #[test]
    fn the_snapshot_holds_no_secret_and_no_token_location() {
        let mut saved = instance(A, "Alpha", 8765);
        saved.description = Some("work notes".into());
        saved.allow_hosts = vec!["mcp.example:443".into()];
        let shot = one(
            status(saved.clone(), ServerState::Running, Some(8765)),
            Some(saved),
        );
        let all = format!("{shot:?}");
        for banned in ["token", "Token", "http-token", "mcp-publications", "Bearer"] {
            assert!(!all.contains(banned), "{banned}: {all}");
        }
        for lang in [Lang::Ja, Lang::En] {
            for (tab, _) in TABS {
                for value in values(tab, &shot.instances[0], lang) {
                    assert!(!value.contains("http-token"), "{value}");
                }
            }
        }
    }

    // ---- Slice 2C-4: editing ----

    fn draft_of(saved: Vec<Instance>) -> Draft {
        Draft::new(Disk::Present(crate::settings::Settings {
            instances: saved,
            ..Default::default()
        }))
    }

    #[test]
    fn the_list_with_a_draft_shows_names_as_typed_marks_changes_and_new_ones() {
        let (alpha, beta) = (instance(A, "Alpha", 8765), instance(B, "Beta", 8766));
        let shot = snapshot(
            vec![
                status(alpha.clone(), ServerState::Running, Some(8765)),
                status(beta.clone(), ServerState::Stopped, None),
            ],
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        let mut draft = draft_of(vec![alpha.clone(), beta.clone()]);
        // Unchanged: the snapshot's list.
        assert_eq!(
            edit_rows(&shot, Some(&draft), Lang::En),
            list_rows(&shot, Lang::En)
        );
        assert_eq!(edit_rows(&shot, None, Lang::En), list_rows(&shot, Lang::En));
        draft.set_text(A, Field::Name, "Alpha 2");
        let new = "3b241101-e2bb-4255-8caf-4136c566a962";
        draft.add(new.into(), "New server").unwrap();
        draft.set_text(new, Field::Name, "");
        let rows = edit_rows(&shot, Some(&draft), Lang::En);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "Alpha 2 (unsaved)");
        assert_eq!(
            rows[0].state,
            instance_word(Lang::En, &shot.instances[0].status)
        );
        assert_eq!(rows[1].name, "Beta");
        assert_eq!(rows[2].id, new);
        assert_eq!(rows[2].name, "(no name) (unsaved)");
        assert_eq!(rows[2].state, t(Lang::En, Key::DialogStateNew));
        // An instance the manager lists that the file no longer has is shown after, as it is.
        let removed = draft_of(vec![alpha]);
        let rows = edit_rows(&shot, Some(&removed), Lang::Ja);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [A, B]
        );
        assert_eq!(rows[1].name, "Beta");
    }

    #[test]
    fn the_line_of_the_draft_says_what_it_changes_and_why_it_cannot_be_saved() {
        let alpha = instance(A, "Alpha", 8765);
        let mut draft = draft_of(vec![alpha]);
        let line = |draft: &Draft, writable, saving, message| {
            notice_text(Lang::En, saving, message, writable, Some(draft))
        };
        assert_eq!(
            line(&draft, Writable::Yes, false, None),
            t(Lang::En, Key::NoticeClean)
        );
        draft.set_text(A, Field::ListenPort, "9100");
        draft.set_text(A, Field::Name, "Alpha 2");
        assert_eq!(
            line(&draft, Writable::Yes, false, None),
            "Unsaved changes: Alpha 2 (Instance name, Listen port)"
        );
        // A save that runs, unless a message says more (it cannot be closed meanwhile).
        assert_eq!(
            line(&draft, Writable::Yes, true, None),
            t(Lang::En, Key::NoticeSaving)
        );
        let busy = t(Lang::En, Key::NoticeCloseWhileSaving);
        assert_eq!(line(&draft, Writable::Yes, true, Some(&busy)), busy);
        // Why it cannot be saved, with what would be lost.
        for (writable, key) in [
            (Writable::Reading, Key::NoticeReadOnlyReading),
            (Writable::Unusable, Key::NoticeReadOnlyUnusable),
            (Writable::Ended, Key::NoticeReadOnlyEnded),
        ] {
            let said = line(&draft, writable, false, None);
            assert!(said.starts_with(&t(Lang::En, key)), "{said}");
            assert!(
                said.contains("Alpha 2 (Instance name, Listen port)"),
                "{said}"
            );
        }
        let new = "3b241101-e2bb-4255-8caf-4136c566a962";
        draft.add(new.into(), "New server").unwrap();
        assert!(changes_text(&draft, Lang::Ja).contains("New server 1（新規）"));
        assert_eq!(
            notice_text(Lang::Ja, false, None, Writable::Unusable, None),
            t(Lang::Ja, Key::NoticeReadOnlyUnusable)
        );
    }

    #[test]
    fn a_refusal_names_the_instance_the_field_and_what_the_rule_asks_for() {
        let mut draft = draft_of(vec![instance(A, "Alpha", 8765), instance(B, "Beta", 8766)]);
        draft.set_text(B, Field::ListenPort, "8765");
        let problem = draft.check().unwrap_err();
        assert_eq!(
            problem_text(&problem, &draft, Lang::En),
            format!(
                "Check the input (Beta, Listen port): {}",
                t(Lang::En, Key::ErrDuplicatePort)
            )
        );
        draft.set_text(B, Field::ListenPort, "8766");
        draft.set_text(B, Field::TargetVault, "");
        let problem = draft.check().unwrap_err();
        assert!(
            problem_text(&problem, &draft, Lang::Ja).ends_with(&t(Lang::Ja, Key::ErrVaultMissing))
        );
        draft.set_text(B, Field::TargetVault, r"\\server\share\v.sqlite3");
        let problem = draft.check().unwrap_err();
        assert!(problem_text(&problem, &draft, Lang::Ja).ends_with(&t(Lang::Ja, Key::ErrVaultPath)));
        for (code, key) in [
            ("port_not_number", Key::ErrPort),
            ("allow_hosts", Key::ErrHosts),
            ("name", Key::ErrName),
            ("too_large", Key::ErrTooLarge),
            ("instances", Key::ErrTooMany),
        ] {
            let said = problem_text(
                &Problem {
                    id: None,
                    field: None,
                    code,
                },
                &draft,
                Lang::En,
            );
            assert!(said.ends_with(&t(Lang::En, key)), "{code}: {said}");
        }
    }

    #[test]
    fn each_result_of_a_save_is_said_as_what_it_is() {
        let say = |outcome, applied, held| outcome_text(&outcome, applied, held, Lang::En);
        assert_eq!(
            say(SaveOutcome::Saved, true, false),
            t(Lang::En, Key::NoticeSaved)
        );
        assert_eq!(
            say(SaveOutcome::Saved, true, true),
            t(Lang::En, Key::NoticeSavedTargetHeld)
        );
        assert_eq!(
            say(SaveOutcome::Saved, false, false),
            t(Lang::En, Key::NoticeSavedNotApplied)
        );
        for (conflict, key) in [
            (Conflict::Changed, Key::NoticeConflictChanged),
            (Conflict::Removed, Key::NoticeConflictRemoved),
            (Conflict::Created, Key::NoticeConflictCreated),
            (Conflict::Unreadable, Key::NoticeConflictUnreadable),
        ] {
            assert_eq!(
                say(SaveOutcome::Conflict(conflict), false, false),
                t(Lang::En, key)
            );
        }
        assert!(say(
            SaveOutcome::Conflict(Conflict::Unusable("settings_v1_needs_update".into())),
            false,
            false
        )
        .contains("settings_v1_needs_update"));
        assert_eq!(
            say(SaveOutcome::Failed, false, false),
            t(Lang::En, Key::NoticeSaveFailed)
        );
        let unknown = say(SaveOutcome::Unknown, false, false);
        assert_eq!(unknown, t(Lang::En, Key::NoticeSaveUnknown));
        // "Not known" is never "not saved" nor "saved".
        assert!(!unknown.starts_with("Saved") && !unknown.contains("was not changed"));
        // A save that took and was not applied (the quit) never says it was applied.
        assert!(!say(SaveOutcome::Saved, false, true).contains("held"));
    }

    #[test]
    fn a_save_result_reaches_only_its_own_request_and_generation() {
        let done = |id| SaveView::Done {
            id,
            outcome: SaveOutcome::Saved,
            applied: true,
        };
        // The dialog takes only the result of the request it waits for.
        assert_eq!(
            settled(7, &done(7)),
            Some(Settled::Done {
                outcome: SaveOutcome::Saved,
                applied: true
            })
        );
        assert_eq!(settled(7, &done(6)), None, "an earlier request's result");
        assert_eq!(settled(7, &SaveView::Saving(7)), None);
        assert_eq!(settled(7, &SaveView::Idle), None);
        assert_eq!(settled(7, &SaveView::NotSent(7)), Some(Settled::NotSent));
        assert_eq!(settled(7, &SaveView::NotSent(8)), None);
        // The UI tells a dialog only its own generation's save.
        let last = done(3);
        assert_eq!(
            view_for(2, Some((2, 4)), Some((2, &last))),
            SaveView::Saving(4)
        );
        assert_eq!(view_for(2, None, Some((2, &last))), last);
        assert_eq!(view_for(3, Some((2, 4)), Some((2, &last))), SaveView::Idle);
        assert_eq!(view_for(3, None, Some((2, &last))), SaveView::Idle);
        assert_eq!(view_for(2, Some((1, 4)), None), SaveView::Idle);
    }

    #[test]
    fn a_save_can_be_asked_for_only_while_the_file_is_read_usable_and_the_thread_runs() {
        let basis = Disk::Missing;
        assert_eq!(
            writable(false, ControllerHealth::Live, false, true, Some(&basis)),
            Writable::Yes
        );
        assert_eq!(
            writable(true, ControllerHealth::Live, false, true, Some(&basis)),
            Writable::Quitting
        );
        assert_eq!(
            writable(false, ControllerHealth::Ended, false, true, Some(&basis)),
            Writable::Ended
        );
        assert_eq!(
            writable(false, ControllerHealth::Reading, false, true, Some(&basis)),
            Writable::Reading
        );
        assert_eq!(
            writable(false, ControllerHealth::Live, false, false, Some(&basis)),
            Writable::Unusable
        );
        assert_eq!(
            writable(false, ControllerHealth::Live, false, true, None),
            Writable::Unusable
        );
        // Review round 1 (S2C4-04): a save whose result is not known blocks saving, after the
        // thread's own state (quit, end, first reading).
        assert_eq!(
            writable(false, ControllerHealth::Live, true, true, Some(&basis)),
            Writable::SaveUnknown
        );
        assert_eq!(
            writable(false, ControllerHealth::Ended, true, true, Some(&basis)),
            Writable::Ended
        );
        assert!(read_only_text(Writable::SaveUnknown, Lang::En).is_some());
        assert_eq!(
            writable(false, ControllerHealth::Live, false, true, None),
            Writable::Unusable
        );
        assert_eq!(EditSource::default().writable, Writable::Reading);
    }

    /// Review round 1 (S2C4-08): a result said "not known" first (its thread ended), then the real
    /// one of the same request: taken once; another request's, a repeated one, a "not known"
    /// again, never.
    #[test]
    fn a_late_result_settles_only_the_request_said_not_known_and_only_once() {
        let done = |id, outcome| SaveView::Done {
            id,
            outcome,
            applied: true,
        };
        let mut track = SaveTrack::default();
        track.start(5);
        assert_eq!(track.on_view(&SaveView::Saving(5)), None);
        assert_eq!(
            track.on_view(&done(4, SaveOutcome::Saved)),
            None,
            "an older request"
        );
        assert_eq!(
            track.on_view(&done(5, SaveOutcome::Unknown)),
            Some(Resolution::Settled(Settled::Done {
                outcome: SaveOutcome::Unknown,
                applied: true
            }))
        );
        assert_eq!(track.unknown, Some(5));
        // The same "not known" again, and another request's result: nothing.
        assert_eq!(track.on_view(&done(5, SaveOutcome::Unknown)), None);
        assert_eq!(track.on_view(&done(6, SaveOutcome::Saved)), None);
        assert_eq!(track.on_view(&SaveView::NotSent(5)), None);
        // Its real result: once.
        for late in [SaveOutcome::Saved, SaveOutcome::Failed] {
            let mut t = track;
            assert_eq!(
                t.on_view(&done(5, late.clone())),
                Some(Resolution::Late(Settled::Done {
                    outcome: late.clone(),
                    applied: true
                }))
            );
            assert_eq!(t.on_view(&done(5, late)), None, "a repeated result");
            assert_eq!(t, SaveTrack::default());
        }
        // A new request no longer follows the earlier one.
        let mut t = track;
        t.start(7);
        assert_eq!(t.on_view(&done(5, SaveOutcome::Saved)), None);
        // Another generation's views never reach this dialog (`view_for`), so they settle nothing.
        assert_eq!(
            view_for(3, None, Some((2, &done(5, SaveOutcome::Saved)))),
            SaveView::Idle
        );
    }

    #[test]
    fn a_new_instance_has_read_only_values_that_say_not_saved_and_never_a_running_one() {
        let new = "3b241101-e2bb-4255-8caf-4136c566a962";
        for lang in [Lang::Ja, Lang::En] {
            for (tab, _) in TABS {
                let shown = unsaved_values(tab, new, lang);
                assert_eq!(shown.len(), value_count(rows(tab)), "{tab:?}");
                assert!(shown.iter().all(|v| !v.is_empty()));
                assert!(!shown.iter().any(|v| v.contains("127.0.0.1")), "{shown:?}");
                assert!(shown.contains(&new.to_owned()) || tab == Tab::Access);
            }
        }
        assert_eq!(
            unsaved_values(Tab::Access, new, Lang::En)[3],
            t(Lang::En, Key::ValuePublicationUnknown)
        );
        // Every editable field has its row, on the page it is said to be on.
        for field in crate::draft::FIELDS {
            let row = rows(TABS[field_page(field)].0)[field_row(field)];
            assert_eq!(row.edit, Some(field));
            assert_eq!(row.label, Some(field_key(field)));
        }
    }

    #[test]
    fn the_selection_follows_the_instance_id_never_the_row_or_the_name() {
        let ids = [A, B];
        // The same id, wherever it moved.
        assert_eq!(reselect(Some(B), Some(1), &[B, A]), Some(0));
        assert_eq!(reselect(Some(A), Some(0), &ids), Some(0));
        // Renamed: the id is the same, so is the selection (names are not looked at).
        assert_eq!(reselect(Some(B), Some(1), &ids), Some(1));
        // Gone: the row now where it was, or the last; never a row that does not exist.
        let c = "3b241101-e2bb-4255-8caf-4136c566a962";
        assert_eq!(reselect(Some(c), Some(1), &ids), Some(1));
        assert_eq!(reselect(Some(c), Some(5), &ids), Some(1));
        assert_eq!(reselect(Some(c), None, &ids), Some(0));
        // Nothing selected before: the first. An empty list: none.
        assert_eq!(reselect(None, None, &ids), Some(0));
        assert_eq!(reselect(Some(A), Some(0), &[]), None);
        assert_eq!(reselect(None, None, &[]), None);
        // 32 instances (the most a file may name) and one more removed.
        let many: Vec<String> = (0..33)
            .map(|n| format!("00000000-0000-4000-8000-{n:012}"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(reselect(Some(refs[31]), Some(31), &refs), Some(31));
        assert_eq!(reselect(Some(refs[32]), Some(32), &refs[..32]), Some(31));
    }

    #[test]
    fn the_list_keeps_the_settings_order_and_two_instances_of_one_name_stay_apart() {
        // The file forbids two names alike; a removed instance named like a new one may still be
        // listed: the rows are told apart by their ids.
        let mut gone = status(instance(B, "Alpha", 8766), ServerState::Stopped, None);
        gone.hold = Some(Hold::Removed);
        let shot = snapshot(
            vec![
                status(instance(A, "Alpha", 8765), ServerState::Running, Some(8765)),
                gone,
            ],
            SettingsNote::InForce,
            ControllerHealth::Live,
            true,
        );
        let rows = list_rows(&shot, Lang::En);
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [A, B]
        );
        assert_eq!(rows[0].name, rows[1].name);
        assert_eq!(rows[1].state, "Removed");
    }
}
