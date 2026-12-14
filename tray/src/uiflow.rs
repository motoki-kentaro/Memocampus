//! Decisions of the UI thread that do not need Windows (Issue #105, Slice 2B, review round 2), so
//! that their abnormal paths are tested here: the stage of the menu's modal loop (NEW-4), the
//! quit's wait for an open menu to close (NEW-1), what a controller report changes (NEW-5), and
//! the phases of the settings dialog (Slice 2C-2, `DialogFlow`).
//! `ui` feeds them the events Windows delivers and carries out what they decide.

/// Where the menu's modal loop is. `ui` keeps it in a static, because the icon window's subclass
/// (where `WM_ENTERMENULOOP` / `WM_EXITMENULOOP` arrive) has no access to the UI state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuStage {
    /// No menu loop: the menu may be rebuilt and its handles dropped.
    Closed = 0,
    /// A menu loop runs: its handles are in use.
    Open = 1,
    /// The loop ended; what it may have posted (a click's command, the click's report) is not
    /// handled yet. Nothing is rebuilt until it is, so that click still names the menu now shown.
    Closing = 2,
}

impl MenuStage {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Open,
            2 => Self::Closing,
            _ => Self::Closed,
        }
    }

    /// The loop began (again).
    pub fn entered(self) -> Self {
        Self::Open
    }

    /// The loop ended: closing until its posted messages are handled.
    pub fn exited(self) -> Self {
        Self::Closing
    }

    /// The last hop after the loop ended was handled. A loop that began again meanwhile stays open.
    pub fn settled(self) -> Self {
        match self {
            Self::Open => Self::Open,
            Self::Closing | Self::Closed => Self::Closed,
        }
    }

    /// Whether the menu may be rebuilt (its handles dropped) now.
    pub fn may_rebuild(self) -> bool {
        self == Self::Closed
    }
}

/// Watch ticks that must see the same ended loop still `Closing` before its end counts as handled
/// although its notice never came (review round 2, R2-F1).
pub const MENU_STALE_TICKS: u8 = 2;

/// The watch over a menu loop's end (review round 2, R2-F1). The end of a loop is proved by its own
/// `WM_EXITMENULOOP` (counted: `exited`); the two hops after it only put its handling behind what
/// the loop posted. When a hop is lost, the stage would stay `Closing` for ever: then the watch
/// timer settles it, but only:
/// - while the stage is `Closing` (never `Open`: a loop that runs is never settled), and no loop has
///   begun since (`entered == exited`);
/// - for the same ended loop on `MENU_STALE_TICKS` ticks in a row (a `WM_TIMER` is made only when
///   no posted message waits, so the hops are not merely queued; the margin covers the rest). What
///   arrives later anyway (a click of the old menu) is checked as ever: by its menu's build number
///   and against the state of the moment.
///
/// A notice names the ended loop it is for: one of an earlier loop never settles a later one.
#[derive(Debug, Clone, Default)]
pub struct MenuCloseWatch {
    exit: u64,
    ticks: u8,
}

impl MenuCloseWatch {
    /// Whether a notice for the ended loop `exit` is about the latest one (`exited` loops ended).
    pub fn notice_is_current(exit: u64, exited: u64) -> bool {
        exit == exited
    }

    /// A watch tick: whether the latest loop's end is to be handled now, its notice being lost.
    pub fn tick(&mut self, stage: MenuStage, entered: u64, exited: u64) -> bool {
        if stage != MenuStage::Closing || entered != exited {
            self.ticks = 0;
            self.exit = exited;
            return false;
        }
        if self.exit != exited {
            self.exit = exited;
            self.ticks = 0;
        }
        self.ticks = self.ticks.saturating_add(1);
        if self.ticks >= MENU_STALE_TICKS {
            self.ticks = 0;
            return true;
        }
        false
    }
}

/// What the quit does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuitStep<R> {
    /// Remove the icon and destroy the window: no menu loop uses their handles.
    Finish(R),
    /// A menu loop may still use the handles: wait for it to end, until the deadline.
    Wait,
    /// The deadline passed and the end of the loop was never seen: the handles may still be in
    /// use, so nothing is destroyed. The process ends as it is (the system frees its menus and
    /// windows; the job objects end any server still running), as an incomplete quit.
    Abandon(R),
    /// Nothing to do (a repeated or late event).
    Nothing,
}

#[derive(Debug, Clone)]
enum Wait<R> {
    Running,
    /// The quit's report arrived while a menu loop ran.
    ForMenu(R),
    Done,
}

/// The last step of the quit: the icon and the window go only once no menu loop can use them.
/// `EndMenu` asks the loop to end, but neither its success nor its failure proves that it ended:
/// only the loop's own end (`WM_EXITMENULOOP`, then our hops) does. Without it, the deadline ends
/// the process without destroying anything.
#[derive(Debug, Clone)]
pub struct QuitGate<R> {
    wait: Wait<R>,
}

impl<R> Default for QuitGate<R> {
    fn default() -> Self {
        Self {
            wait: Wait::Running,
        }
    }
}

impl<R> QuitGate<R> {
    /// The quit's report: the supervisors and the operations thread are done. `end_menu` asks an
    /// open menu loop to end; what it returns is only for the log.
    pub fn report(
        &mut self,
        report: R,
        stage: MenuStage,
        end_menu: impl FnOnce() -> bool,
    ) -> (QuitStep<R>, Option<bool>) {
        if !matches!(self.wait, Wait::Running) {
            return (QuitStep::Nothing, None); // the quit is finishing already: once is enough
        }
        if stage.may_rebuild() {
            self.wait = Wait::Done;
            return (QuitStep::Finish(report), None);
        }
        self.wait = Wait::ForMenu(report);
        let asked = end_menu();
        (QuitStep::Wait, Some(asked))
    }

    /// The menu loop's end was handled (`MenuStage::settled` gave `Closed`).
    pub fn menu_closed(&mut self) -> QuitStep<R> {
        match std::mem::replace(&mut self.wait, Wait::Done) {
            Wait::ForMenu(report) => QuitStep::Finish(report),
            other => {
                self.wait = other;
                QuitStep::Nothing
            }
        }
    }

    /// The wait for the menu ran out (its timer, or the session's end).
    pub fn deadline(&mut self) -> QuitStep<R> {
        match std::mem::replace(&mut self.wait, Wait::Done) {
            Wait::ForMenu(report) => QuitStep::Abandon(report),
            other => {
                self.wait = other;
                QuitStep::Nothing
            }
        }
    }

    /// The timer that bounds the wait was set (`armed`) or could not be (R3-1): without it nothing
    /// would ever end the wait, so its failure is the deadline, at once.
    pub fn armed(&mut self, armed: bool) -> QuitStep<R> {
        if armed {
            QuitStep::Nothing
        } else {
            self.deadline()
        }
    }

    /// Waiting for an open menu to close.
    pub fn is_waiting(&self) -> bool {
        matches!(self.wait, Wait::ForMenu(_))
    }

    /// No operation is carried out once the quit's report arrived (the wake gate refuses them
    /// before that already; this holds whatever reaches the UI thread anyway).
    pub fn accepts_operations(&self) -> bool {
        matches!(self.wait, Wait::Running)
    }
}

/// Where the settings dialog is (Issue #105, Slice 2C-2). The dialog is modeless (it runs in the
/// tray's own message loop), and modal for the user: from the moment a request to show it is
/// accepted until its window is seen to be destroyed, no tray operation is carried out.
///
/// | phase | meaning | operations | leaves on |
/// |---|---|---|---|
/// | `Closed` | no dialog, none asked for | accepted | `request` → `Requested` |
/// | `Requested` | asked for; waits for the menu loop to end and for the operations already handed to the operations thread to finish. `scheduled`: the creation was posted under this generation and not yet reported | refused | `begin_create` (schedules), `created` → `Open`, `create_failed` / `destroyed` / `quit` → `Closed` |
/// | `Open` | the window of `generation` exists | refused | `close_asked` → `Closing`, `destroyed` → `Closed`, `quit` → `Closing` |
/// | `Closing` | its window is being destroyed; the end is not seen yet | refused | `destroyed` → `Closed` |
///
/// Every event that names a generation is ignored unless it is the current one, so a late event of
/// an earlier dialog never changes a later one. Once `quit` was called no dialog is shown again.
///
/// Events are only reasons to look again (review round 1): a report of the window may be lost, so
/// `reconcile` puts the phase back in line with what the window really is (`DialogSeen`), and never
/// accepts operations again while a window of the dialog exists. It runs whenever the UI handles
/// messages and on the UI's watch timer (`tick`), which needs no event at all:
///
/// | phase | seen | without a tick | on a tick |
/// |---|---|---|---|
/// | `Requested{Some(g)}` | `Alive` | `Open{g}` (its report was lost) | same |
/// | `Requested{Some(g)}` | `Failed` / `Gone` | `Closed` | same |
/// | `Requested{Some(g)}` | `Running` | nothing: never closed for a creation that runs | same |
/// | `Requested{Some(g)}` | `NotRun` | nothing (the posted creation may still be queued) | after `STALE_TICKS` ticks the creation is lost: scheduled again under a new generation (at most `RESCHEDULES` times, then `Closed`) |
/// | `Open{g}` / `Closing{g}` | `Gone` | `Closed` (its report was lost) | same |
/// | `Closing{g}` | `Alive` | nothing | destroyed again; after `DESTROY_RETRIES` ticks back to `Open{g}` (the user can close it again), never while quitting |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogPhase {
    Closed,
    Requested { scheduled: Option<u64> },
    Open { generation: u64 },
    Closing { generation: u64 },
}

/// The answer to a request to show the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogRequest {
    /// Taken: the dialog is shown as soon as nothing else is in the way (`begin_create`).
    Accepted,
    /// The dialog of this generation is shown already: brought to the front, nothing else.
    Front(u64),
    /// Already asked for, or still closing: nothing happens.
    Pending,
    /// The tray is quitting: no dialog any more.
    Quitting,
}

/// What a report of a creation asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogCreated {
    /// It is the dialog now shown.
    Open,
    /// Nobody waits for this window any more (the quit came, or it is not the one expected): it is
    /// destroyed at once, never shown as the dialog.
    Destroy,
    /// A late report of the window the phase is about already (seen made by `reconcile` before its
    /// report came): nothing to do. Never destroyed for it.
    Known,
}

/// How the dialog is shown in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogShown {
    None,
    /// Asked for or closing: no window to bring to the front.
    Pending,
    Open,
}

/// What the window of the phase's generation really is (read from `dialog`, not from its reports).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogSeen {
    /// No creation of this generation has run (it is still queued, or its posted message was lost).
    NotRun,
    /// Its creation is running now (`CreateDialogIndirectParamW` has not returned).
    Running,
    /// Its window exists.
    Alive,
    /// Its creation failed: no window.
    Failed,
    /// Its window was made and is destroyed.
    Gone,
}

/// What `reconcile` (or `create_lost`) changed, for the UI to carry out and log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogFix {
    Nothing,
    /// The window of this generation exists: now `Open` (its report of the creation was lost).
    Opened(u64),
    /// The window of this generation does not exist (any more): now `Closed`.
    Closed(u64),
    /// The creation of this generation is lost before it ran: scheduled again (`begin_create`).
    Rescheduled(u64),
    /// Lost too often: the request is dropped, now `Closed` (no window was ever made).
    Dropped(u64),
    /// The window of this generation is still there while closing: destroy it again.
    DestroyAgain(u64),
    /// It could not be destroyed: shown as open again, so it can be closed again. Never while
    /// quitting (the quit keeps destroying it).
    BackToOpen(u64),
}

/// Watch ticks without the creation having run before it counts as lost. A tick (`WM_TIMER`) is
/// only made when no posted message waits, so one is enough in principle; two leave a margin.
pub const STALE_TICKS: u8 = 2;
/// How often a lost creation is scheduled again before the request is dropped.
pub const RESCHEDULES: u8 = 3;
/// Ticks of destroying a window that stays before it is shown as open again.
pub const DESTROY_RETRIES: u8 = 3;

#[derive(Debug, Clone)]
pub struct DialogFlow {
    phase: DialogPhase,
    last_generation: u64,
    quitting: bool,
    /// Watch ticks spent in the current phase (reset whenever the phase changes).
    ticks: u8,
    /// Creations of the current request that were lost and scheduled again.
    reschedules: u8,
}

impl Default for DialogFlow {
    fn default() -> Self {
        Self {
            phase: DialogPhase::Closed,
            last_generation: 0,
            quitting: false,
            ticks: 0,
            reschedules: 0,
        }
    }
}

impl DialogFlow {
    pub fn phase(&self) -> DialogPhase {
        self.phase
    }

    fn set(&mut self, phase: DialogPhase) {
        if phase != self.phase {
            self.ticks = 0;
        }
        if matches!(phase, DialogPhase::Closed | DialogPhase::Open { .. }) {
            self.reschedules = 0;
        }
        self.phase = phase;
    }

    /// The generation of the window the phase is about, if any.
    pub fn generation(&self) -> Option<u64> {
        match self.phase {
            DialogPhase::Requested {
                scheduled: Some(generation),
            }
            | DialogPhase::Open { generation }
            | DialogPhase::Closing { generation } => Some(generation),
            DialogPhase::Closed | DialogPhase::Requested { scheduled: None } => None,
        }
    }

    /// The posted creation of `generation` was not delivered (`PostMessageW` failed): scheduled
    /// again by the next `begin_create` (the watch timer's, not at once), or dropped when that
    /// happened too often.
    pub fn create_lost(&mut self, generation: u64) -> DialogFix {
        if self.phase
            != (DialogPhase::Requested {
                scheduled: Some(generation),
            })
        {
            return DialogFix::Nothing;
        }
        if self.quitting || self.reschedules >= RESCHEDULES {
            self.set(DialogPhase::Closed);
            return DialogFix::Dropped(generation);
        }
        self.reschedules += 1;
        self.set(DialogPhase::Requested { scheduled: None });
        DialogFix::Rescheduled(generation)
    }

    /// Puts the phase in line with what the window of its generation really is (`seen`; see the
    /// table above). `tick`: called by the watch timer.
    pub fn reconcile(&mut self, seen: DialogSeen, tick: bool) -> DialogFix {
        match (self.phase, seen) {
            (DialogPhase::Requested { scheduled: Some(g) }, DialogSeen::Alive) => {
                match self.created(g) {
                    DialogCreated::Open => DialogFix::Opened(g),
                    // Not reachable (the quit leaves `Requested`); the UI destroys strays anyway.
                    DialogCreated::Destroy | DialogCreated::Known => DialogFix::Nothing,
                }
            }
            (
                DialogPhase::Requested { scheduled: Some(g) },
                DialogSeen::Failed | DialogSeen::Gone,
            ) => {
                self.set(DialogPhase::Closed);
                DialogFix::Closed(g)
            }
            (DialogPhase::Requested { scheduled: Some(_) }, DialogSeen::Running) => {
                self.ticks = 0;
                DialogFix::Nothing
            }
            (DialogPhase::Requested { scheduled: Some(g) }, DialogSeen::NotRun) if tick => {
                self.ticks = self.ticks.saturating_add(1);
                if self.ticks >= STALE_TICKS {
                    self.create_lost(g)
                } else {
                    DialogFix::Nothing
                }
            }
            (
                DialogPhase::Open { generation: g } | DialogPhase::Closing { generation: g },
                DialogSeen::Gone | DialogSeen::Failed | DialogSeen::NotRun,
            ) => {
                self.set(DialogPhase::Closed);
                DialogFix::Closed(g)
            }
            (DialogPhase::Closing { generation: g }, DialogSeen::Alive) if tick => {
                self.ticks = self.ticks.saturating_add(1);
                if self.ticks > DESTROY_RETRIES && !self.quitting {
                    self.set(DialogPhase::Open { generation: g });
                    DialogFix::BackToOpen(g)
                } else {
                    DialogFix::DestroyAgain(g)
                }
            }
            _ => DialogFix::Nothing,
        }
    }

    /// A request that waits for a menu loop whose end can be confirmed by nothing (its notice could
    /// not be posted and no watch timer could be set, R2-F1): dropped, operations accepted again.
    /// Only a request that has not been scheduled; the menu itself is left as it is (its handles
    /// stay until a loop is seen to end). Not the user's cancel (none is offered).
    pub fn drop_waiting(&mut self) -> bool {
        if self.phase == (DialogPhase::Requested { scheduled: None }) {
            self.set(DialogPhase::Closed);
            true
        } else {
            false
        }
    }

    /// A window of `generation` exists that the phase is not about (a creation reported to nobody):
    /// destroyed by the UI. From `Closed` it is closing now, so operations stay refused until it is
    /// seen gone. Whether the UI should destroy it.
    pub fn stray(&mut self, generation: u64) -> bool {
        if self.generation() == Some(generation) {
            return false;
        }
        if self.phase == DialogPhase::Closed {
            self.set(DialogPhase::Closing { generation });
        }
        true
    }

    /// No tray operation is carried out unless this is false (checked when an operation is
    /// handled, not when it was clicked).
    pub fn blocks_operations(&self) -> bool {
        self.phase != DialogPhase::Closed
    }

    pub fn shown(&self) -> DialogShown {
        match self.phase {
            DialogPhase::Closed => DialogShown::None,
            DialogPhase::Open { .. } => DialogShown::Open,
            DialogPhase::Requested { .. } | DialogPhase::Closing { .. } => DialogShown::Pending,
        }
    }

    /// The user asked for the dialog.
    pub fn request(&mut self) -> DialogRequest {
        if self.quitting {
            return DialogRequest::Quitting;
        }
        match self.phase {
            DialogPhase::Closed => {
                self.set(DialogPhase::Requested { scheduled: None });
                DialogRequest::Accepted
            }
            DialogPhase::Open { generation } => DialogRequest::Front(generation),
            DialogPhase::Requested { .. } | DialogPhase::Closing { .. } => DialogRequest::Pending,
        }
    }

    /// The creation may be posted now: when a request waits, no creation of it is posted yet, no
    /// menu loop runs or has messages left (`menu_closed`) and no operation handed to the
    /// operations thread is unfinished (`operations_idle`). The generation of the dialog to make.
    pub fn begin_create(&mut self, menu_closed: bool, operations_idle: bool) -> Option<u64> {
        if self.quitting || !menu_closed || !operations_idle {
            return None;
        }
        match self.phase {
            DialogPhase::Requested { scheduled: None } => {
                self.last_generation += 1;
                let generation = self.last_generation;
                self.set(DialogPhase::Requested {
                    scheduled: Some(generation),
                });
                Some(generation)
            }
            _ => None,
        }
    }

    /// The posted creation is about to run: whether it still should. A menu loop that began again
    /// in between puts it back to waiting (`begin_create` posts it again once the loop ended).
    pub fn create_due(&mut self, generation: u64, menu_closed: bool) -> bool {
        if self.quitting
            || self.phase
                != (DialogPhase::Requested {
                    scheduled: Some(generation),
                })
        {
            return false;
        }
        if !menu_closed {
            self.set(DialogPhase::Requested { scheduled: None });
            return false;
        }
        true
    }

    /// The window of `generation` was made.
    pub fn created(&mut self, generation: u64) -> DialogCreated {
        if !self.quitting
            && self.phase
                == (DialogPhase::Requested {
                    scheduled: Some(generation),
                })
        {
            self.set(DialogPhase::Open { generation });
            DialogCreated::Open
        } else if self.phase == (DialogPhase::Open { generation })
            || self.phase == (DialogPhase::Closing { generation })
        {
            DialogCreated::Known
        } else {
            DialogCreated::Destroy
        }
    }

    /// The window of `generation` could not be made: back to `Closed`, operations accepted again.
    pub fn create_failed(&mut self, generation: u64) -> bool {
        if self.phase
            == (DialogPhase::Requested {
                scheduled: Some(generation),
            })
        {
            self.set(DialogPhase::Closed);
            true
        } else {
            false
        }
    }

    /// OK, Cancel, Esc or the close button of the dialog of `generation`: whether to destroy it.
    pub fn close_asked(&mut self, generation: u64) -> bool {
        if self.phase == (DialogPhase::Open { generation }) {
            self.set(DialogPhase::Closing { generation });
            true
        } else {
            false
        }
    }

    /// The window of `generation` was destroyed (its `WM_NCDESTROY`). Only now are operations
    /// accepted again. A creation that was still to be reported waits no more.
    pub fn destroyed(&mut self, generation: u64) -> bool {
        match self.phase {
            DialogPhase::Open { generation: g } | DialogPhase::Closing { generation: g }
                if g == generation =>
            {
                self.set(DialogPhase::Closed);
                true
            }
            DialogPhase::Requested { scheduled: Some(g) } if g == generation => {
                self.set(DialogPhase::Closed);
                true
            }
            _ => false,
        }
    }

    /// The quit began: for good, no dialog is shown again. A request that waits is dropped; a
    /// dialog that is shown (or closing) is to be destroyed: its generation.
    pub fn quit(&mut self) -> DialogQuit {
        self.quitting = true;
        match self.phase {
            DialogPhase::Closed => DialogQuit::Nothing,
            DialogPhase::Requested { .. } => {
                self.set(DialogPhase::Closed);
                DialogQuit::Cancelled
            }
            DialogPhase::Open { generation } | DialogPhase::Closing { generation } => {
                self.set(DialogPhase::Closing { generation });
                DialogQuit::Destroy(generation)
            }
        }
    }
}

/// What the quit does with the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogQuit {
    Nothing,
    /// A request that was waiting is dropped (a creation already posted is destroyed when it is
    /// reported: `created` says `Destroy`).
    Cancelled,
    Destroy(u64),
}

/// What a controller report changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerStep {
    /// Keep it as the controller state shown.
    pub take: bool,
    /// A new reading of the settings file: hand it to the manager.
    pub apply: bool,
    /// Draw again.
    pub refresh: bool,
    /// Forget a failed copy (anything the controller reports now is newer).
    pub forget_copy_failure: bool,
}

/// `revision`: the report's; `seen`: the newest handed to the manager. `same`: the report equals
/// the one shown; `started`: the instances' auto-start has been done; `copy_failed`: a failed copy
/// is shown now.
pub fn controller_step(
    revision: u64,
    seen: u64,
    same: bool,
    started: bool,
    copy_failed: bool,
) -> ControllerStep {
    if revision < seen {
        // Older than a reading already taken: never rolls anything back, changes nothing.
        return ControllerStep {
            take: false,
            apply: false,
            refresh: false,
            forget_copy_failure: false,
        };
    }
    if same && started {
        // Nothing new from the controller; but forgetting a shown copy failure changes the view.
        return ControllerStep {
            take: false,
            apply: false,
            refresh: copy_failed,
            forget_copy_failure: true,
        };
    }
    ControllerStep {
        take: true,
        apply: revision > seen,
        refresh: true,
        forget_copy_failure: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_is_rebuilt_only_once_the_loop_ended_and_its_messages_were_handled() {
        let stage = MenuStage::Closed;
        assert!(stage.may_rebuild());
        let open = stage.entered();
        assert!(!open.may_rebuild());
        let closing = open.exited();
        assert!(
            !closing.may_rebuild(),
            "a click it posted is not handled yet"
        );
        assert!(closing.settled().may_rebuild());
        // Opened again before the hops were handled: it stays open.
        assert_eq!(closing.entered().settled(), MenuStage::Open);
        for stage in [MenuStage::Closed, MenuStage::Open, MenuStage::Closing] {
            assert_eq!(MenuStage::from_u8(stage as u8), stage);
        }
        assert_eq!(MenuStage::from_u8(9), MenuStage::Closed);
    }

    #[test]
    fn with_no_menu_open_the_quit_finishes_at_once_and_only_once() {
        let mut gate = QuitGate::default();
        let mut asked = false;
        let (step, end) = gate.report("r", MenuStage::Closed, || {
            asked = true;
            true
        });
        assert_eq!(step, QuitStep::Finish("r"));
        assert_eq!(end, None);
        assert!(!asked, "no menu to end");
        // Re-entered: a second report, a late close, a late deadline change nothing.
        assert_eq!(
            gate.report("again", MenuStage::Closed, || true).0,
            QuitStep::Nothing
        );
        assert_eq!(gate.menu_closed(), QuitStep::Nothing);
        assert_eq!(gate.deadline(), QuitStep::Nothing);
        assert!(!gate.accepts_operations());
    }

    #[test]
    fn an_open_menu_is_waited_for_and_its_close_finishes_the_quit() {
        let mut gate = QuitGate::default();
        let (step, end) = gate.report("r", MenuStage::Open, || true);
        assert_eq!((step, end), (QuitStep::Wait, Some(true)));
        assert!(gate.is_waiting() && !gate.accepts_operations());
        // A report again while waiting (re-entry): ignored, the first is kept.
        assert_eq!(
            gate.report("other", MenuStage::Open, || true).0,
            QuitStep::Nothing
        );
        assert_eq!(gate.menu_closed(), QuitStep::Finish("r"));
        assert_eq!(
            gate.deadline(),
            QuitStep::Nothing,
            "the timer that fires late"
        );
    }

    #[test]
    fn a_failed_end_menu_proves_nothing_the_close_or_the_deadline_decides() {
        // EndMenu fails, the loop ends anyway: finished normally.
        let mut gate = QuitGate::default();
        assert_eq!(
            gate.report("r", MenuStage::Open, || false),
            (QuitStep::Wait, Some(false))
        );
        assert_eq!(gate.menu_closed(), QuitStep::Finish("r"));
        // EndMenu fails and the loop never ends: abandoned at the deadline, never finished.
        let mut gate = QuitGate::default();
        gate.report("r", MenuStage::Open, || false);
        assert_eq!(gate.deadline(), QuitStep::Abandon("r"));
        assert_eq!(
            gate.menu_closed(),
            QuitStep::Nothing,
            "a late close destroys nothing"
        );
    }

    #[test]
    fn end_menu_succeeding_without_the_loop_ending_is_abandoned_at_the_deadline() {
        let mut gate = QuitGate::default();
        assert_eq!(
            gate.report("r", MenuStage::Open, || true),
            (QuitStep::Wait, Some(true))
        );
        assert_eq!(gate.deadline(), QuitStep::Abandon("r"));
        assert_eq!(
            gate.report("r2", MenuStage::Closed, || true).0,
            QuitStep::Nothing
        );
    }

    #[test]
    fn a_wait_whose_timer_cannot_be_set_is_abandoned_at_once() {
        let mut gate = QuitGate::default();
        assert_eq!(gate.report("r", MenuStage::Open, || true).0, QuitStep::Wait);
        assert_eq!(gate.armed(false), QuitStep::Abandon("r"));
        assert!(!gate.is_waiting());
        // Nothing finishes it afterwards: a late close destroys nothing.
        assert_eq!(gate.menu_closed(), QuitStep::Nothing);
        assert_eq!(gate.deadline(), QuitStep::Nothing);
        // A timer that was set changes nothing: the close or the deadline decides.
        let mut gate = QuitGate::default();
        gate.report("r", MenuStage::Open, || false);
        assert_eq!(gate.armed(true), QuitStep::Nothing);
        assert!(gate.is_waiting());
        assert_eq!(gate.deadline(), QuitStep::Abandon("r"));
    }

    #[test]
    fn a_loop_that_ended_but_whose_messages_are_not_handled_is_still_waited_for() {
        let mut gate = QuitGate::default();
        assert_eq!(
            gate.report("r", MenuStage::Closing, || true).0,
            QuitStep::Wait
        );
        assert_eq!(gate.menu_closed(), QuitStep::Finish("r"));
    }

    #[test]
    fn a_controller_report_is_taken_once_and_an_older_one_never() {
        // New reading: taken, applied, drawn; a shown copy failure is forgotten.
        let step = controller_step(3, 2, false, true, true);
        assert!(step.take && step.apply && step.refresh && step.forget_copy_failure);
        // The same revision with other content (a toggle's result): taken and drawn, not applied.
        let step = controller_step(3, 3, false, true, false);
        assert!(step.take && !step.apply && step.refresh);
        // Older: nothing at all, not even the copy failure is forgotten.
        let step = controller_step(2, 3, false, true, true);
        assert!(!step.take && !step.apply && !step.refresh && !step.forget_copy_failure);
        // The same report again: nothing, unless a shown copy failure goes away (NEW-5).
        let step = controller_step(3, 3, true, true, false);
        assert!(!step.take && !step.apply && !step.refresh && step.forget_copy_failure);
        let step = controller_step(3, 3, true, true, true);
        assert!(!step.take && !step.apply && step.refresh && step.forget_copy_failure);
        // The very first report is always taken (the auto-start follows it).
        let step = controller_step(1, 0, false, false, false);
        assert!(step.take && step.apply && step.refresh);
    }

    /// Requested, scheduled, created: the way a dialog is normally shown.
    fn shown() -> (DialogFlow, u64) {
        let mut flow = DialogFlow::default();
        assert_eq!(flow.request(), DialogRequest::Accepted);
        let generation = flow.begin_create(true, true).expect("scheduled");
        assert!(flow.create_due(generation, true));
        assert_eq!(flow.created(generation), DialogCreated::Open);
        (flow, generation)
    }

    #[test]
    fn a_request_is_taken_once_and_blocks_operations_from_then_on() {
        let mut flow = DialogFlow::default();
        assert!(!flow.blocks_operations());
        assert_eq!(flow.shown(), DialogShown::None);
        assert_eq!(flow.request(), DialogRequest::Accepted);
        assert_eq!(flow.phase(), DialogPhase::Requested { scheduled: None });
        assert!(flow.blocks_operations(), "refused from Requested on");
        assert_eq!(flow.shown(), DialogShown::Pending);
        // Asked again (a double click, a stale menu event): nothing more.
        assert_eq!(flow.request(), DialogRequest::Pending);
        let generation = flow.begin_create(true, true).unwrap();
        assert_eq!(flow.request(), DialogRequest::Pending);
        assert_eq!(flow.begin_create(true, true), None, "scheduled once");
        assert!(flow.blocks_operations());
        assert_eq!(flow.created(generation), DialogCreated::Open);
        assert_eq!(flow.phase(), DialogPhase::Open { generation });
        assert_eq!(flow.shown(), DialogShown::Open);
        assert!(flow.blocks_operations());
        // While it is shown a request only brings it to the front.
        assert_eq!(flow.request(), DialogRequest::Front(generation));
        assert_eq!(flow.begin_create(true, true), None);
    }

    #[test]
    fn the_dialog_waits_for_the_menu_and_for_operations_in_flight() {
        let mut flow = DialogFlow::default();
        flow.request();
        assert_eq!(flow.begin_create(false, true), None, "a menu loop runs");
        assert_eq!(flow.begin_create(true, false), None, "an operation runs");
        assert_eq!(flow.phase(), DialogPhase::Requested { scheduled: None });
        let generation = flow.begin_create(true, true).unwrap();
        // The menu was opened again before the posted creation ran: it waits again.
        assert!(!flow.create_due(generation, false));
        assert_eq!(flow.phase(), DialogPhase::Requested { scheduled: None });
        assert!(flow.blocks_operations());
        // The creation posted earlier is not the one due any more.
        assert!(!flow.create_due(generation, true));
        let again = flow.begin_create(true, true).unwrap();
        assert_ne!(again, generation, "a new generation");
        assert!(flow.create_due(again, true));
        assert_eq!(
            flow.created(generation),
            DialogCreated::Destroy,
            "a window of the earlier schedule is never the dialog"
        );
        assert_eq!(flow.created(again), DialogCreated::Open);
    }

    #[test]
    fn a_failed_creation_goes_back_to_closed_and_operations_are_accepted_again() {
        let mut flow = DialogFlow::default();
        flow.request();
        let generation = flow.begin_create(true, true).unwrap();
        assert!(!flow.create_failed(generation + 1), "not this creation");
        assert!(flow.blocks_operations());
        assert!(flow.create_failed(generation));
        assert_eq!(flow.phase(), DialogPhase::Closed);
        assert!(!flow.blocks_operations());
        // A window that was made after all, but reported late: destroyed, never shown.
        assert_eq!(flow.created(generation), DialogCreated::Destroy);
        assert_eq!(
            flow.request(),
            DialogRequest::Accepted,
            "it can be asked again"
        );
    }

    #[test]
    fn closing_holds_operations_until_the_window_is_seen_destroyed() {
        for close_first in [true, false] {
            let (mut flow, generation) = shown();
            if close_first {
                assert!(flow.close_asked(generation));
                assert_eq!(flow.phase(), DialogPhase::Closing { generation });
                assert!(flow.blocks_operations(), "not destroyed yet");
                assert_eq!(flow.request(), DialogRequest::Pending);
                assert!(!flow.close_asked(generation), "asked once");
            }
            assert!(flow.destroyed(generation));
            assert_eq!(flow.phase(), DialogPhase::Closed);
            assert!(!flow.blocks_operations());
        }
    }

    #[test]
    fn an_event_of_an_earlier_dialog_never_changes_a_later_one() {
        let (mut flow, first) = shown();
        flow.close_asked(first);
        flow.destroyed(first);
        flow.request();
        let second = flow.begin_create(true, true).unwrap();
        assert_ne!(first, second);
        // The first dialog's late events, while the second is being made and once it is shown.
        assert!(!flow.destroyed(first) && !flow.create_failed(first));
        flow.create_due(second, true);
        assert_eq!(flow.created(second), DialogCreated::Open);
        assert!(!flow.close_asked(first));
        assert!(!flow.destroyed(first));
        assert_eq!(flow.phase(), DialogPhase::Open { generation: second });
        assert!(flow.blocks_operations());
    }

    #[test]
    fn a_window_destroyed_before_its_creation_was_reported_waits_no_more() {
        let mut flow = DialogFlow::default();
        flow.request();
        let generation = flow.begin_create(true, true).unwrap();
        assert!(flow.destroyed(generation));
        assert_eq!(flow.phase(), DialogPhase::Closed);
        assert_eq!(flow.created(generation), DialogCreated::Destroy);
        assert_eq!(flow.phase(), DialogPhase::Closed);
    }

    #[test]
    fn the_quit_drops_a_waiting_request_and_shows_no_dialog_any_more() {
        // Waiting, not yet scheduled.
        let mut flow = DialogFlow::default();
        flow.request();
        assert_eq!(flow.quit(), DialogQuit::Cancelled);
        assert_eq!(flow.phase(), DialogPhase::Closed);
        assert_eq!(flow.begin_create(true, true), None);
        // Scheduled: the creation is not due, and a window made anyway is destroyed.
        let mut flow = DialogFlow::default();
        flow.request();
        let generation = flow.begin_create(true, true).unwrap();
        assert_eq!(flow.quit(), DialogQuit::Cancelled);
        assert!(!flow.create_due(generation, true));
        assert_eq!(flow.created(generation), DialogCreated::Destroy);
        // After the quit, from every phase: no request, no creation.
        for mut flow in [DialogFlow::default(), shown().0] {
            flow.quit();
            assert_eq!(flow.request(), DialogRequest::Quitting);
            assert_eq!(flow.begin_create(true, true), None);
            assert_eq!(flow.request(), DialogRequest::Quitting);
        }
        // Nothing to do when nothing is shown.
        assert_eq!(DialogFlow::default().quit(), DialogQuit::Nothing);
    }

    #[test]
    fn the_quit_destroys_a_shown_dialog_and_keeps_operations_refused_until_it_is_gone() {
        let (mut flow, generation) = shown();
        assert_eq!(flow.quit(), DialogQuit::Destroy(generation));
        assert_eq!(flow.phase(), DialogPhase::Closing { generation });
        assert!(flow.blocks_operations());
        // Closing already: destroyed again (harmless), never forgotten.
        assert_eq!(flow.quit(), DialogQuit::Destroy(generation));
        assert!(flow.destroyed(generation));
        assert_eq!(flow.request(), DialogRequest::Quitting);
    }

    /// Requested and scheduled, not yet reported.
    fn scheduled() -> (DialogFlow, u64) {
        let mut flow = DialogFlow::default();
        flow.request();
        let generation = flow.begin_create(true, true).unwrap();
        (flow, generation)
    }

    #[test]
    fn a_window_made_whose_report_was_lost_is_seen_open() {
        for tick in [false, true] {
            let (mut flow, generation) = scheduled();
            assert_eq!(
                flow.reconcile(DialogSeen::Alive, tick),
                DialogFix::Opened(generation)
            );
            assert_eq!(flow.phase(), DialogPhase::Open { generation });
            assert!(flow.blocks_operations(), "a window exists");
            // The report arrives late after all: it changes nothing, and never destroys the
            // dialog now shown (nor one that is closing).
            assert_eq!(flow.created(generation), DialogCreated::Known);
            assert_eq!(flow.phase(), DialogPhase::Open { generation });
            assert!(flow.close_asked(generation));
            assert_eq!(flow.created(generation), DialogCreated::Known);
            assert_eq!(flow.phase(), DialogPhase::Closing { generation });
        }
    }

    #[test]
    fn a_creation_that_failed_or_whose_window_went_unreported_is_closed() {
        for seen in [DialogSeen::Failed, DialogSeen::Gone] {
            let (mut flow, generation) = scheduled();
            assert_eq!(flow.reconcile(seen, false), DialogFix::Closed(generation));
            assert!(!flow.blocks_operations());
            assert!(!flow.create_failed(generation), "a late report: nothing");
        }
    }

    #[test]
    fn a_running_creation_is_never_closed_for_its_missing_window() {
        let (mut flow, generation) = scheduled();
        for _ in 0..10 {
            assert_eq!(
                flow.reconcile(DialogSeen::Running, true),
                DialogFix::Nothing
            );
        }
        assert_eq!(
            flow.phase(),
            DialogPhase::Requested {
                scheduled: Some(generation)
            }
        );
        assert!(flow.blocks_operations());
    }

    #[test]
    fn a_lost_creation_is_scheduled_again_under_a_new_generation_and_the_old_one_never_runs() {
        let (mut flow, first) = scheduled();
        // Without a tick nothing is decided: the posted creation may still wait in the queue.
        for _ in 0..5 {
            assert_eq!(
                flow.reconcile(DialogSeen::NotRun, false),
                DialogFix::Nothing
            );
        }
        assert_eq!(flow.reconcile(DialogSeen::NotRun, true), DialogFix::Nothing);
        assert_eq!(
            flow.reconcile(DialogSeen::NotRun, true),
            DialogFix::Rescheduled(first)
        );
        assert_eq!(flow.phase(), DialogPhase::Requested { scheduled: None });
        assert!(flow.blocks_operations(), "still asked for");
        let second = flow.begin_create(true, true).unwrap();
        assert_ne!(first, second);
        // The lost creation arrives late: not due, and a window it made is not the dialog.
        assert!(!flow.create_due(first, true));
        assert_eq!(flow.created(first), DialogCreated::Destroy);
        assert!(flow.create_due(second, true));
        assert_eq!(flow.created(second), DialogCreated::Open);
    }

    #[test]
    fn a_creation_lost_again_and_again_drops_the_request_and_accepts_operations() {
        let (mut flow, mut generation) = scheduled();
        for _ in 0..RESCHEDULES {
            assert_eq!(
                flow.create_lost(generation),
                DialogFix::Rescheduled(generation)
            );
            generation = flow.begin_create(true, true).unwrap();
        }
        assert_eq!(flow.create_lost(generation), DialogFix::Dropped(generation));
        assert_eq!(flow.phase(), DialogPhase::Closed);
        assert!(!flow.blocks_operations());
        // A new request starts with a fresh count.
        assert_eq!(flow.request(), DialogRequest::Accepted);
        let generation = flow.begin_create(true, true).unwrap();
        assert_eq!(
            flow.create_lost(generation),
            DialogFix::Rescheduled(generation)
        );
        // Not the scheduled creation: nothing.
        assert_eq!(flow.create_lost(generation), DialogFix::Nothing);
    }

    #[test]
    fn a_lost_report_of_the_destruction_closes_the_dialog_only_once_its_window_is_gone() {
        let (mut flow, generation) = shown();
        // Shown, its window there: nothing changes, however often it is looked at.
        for tick in [false, true, true, true, true, true] {
            assert_eq!(flow.reconcile(DialogSeen::Alive, tick), DialogFix::Nothing);
        }
        assert!(flow.blocks_operations());
        // Closing, the window still there (its destruction not run yet): operations stay refused.
        assert!(flow.close_asked(generation));
        assert_eq!(flow.reconcile(DialogSeen::Alive, false), DialogFix::Nothing);
        assert!(flow.blocks_operations());
        // The window went, its report did not come: closed.
        assert_eq!(
            flow.reconcile(DialogSeen::Gone, false),
            DialogFix::Closed(generation)
        );
        assert!(!flow.blocks_operations());
        // The report arrives late, while a later dialog is shown: it changes nothing.
        flow.request();
        let later = flow.begin_create(true, true).unwrap();
        flow.created(later);
        assert!(!flow.destroyed(generation) && !flow.close_asked(generation));
        assert_eq!(flow.phase(), DialogPhase::Open { generation: later });
        // A shown dialog whose window went unreported: closed as well.
        assert_eq!(
            flow.reconcile(DialogSeen::Gone, true),
            DialogFix::Closed(later)
        );
    }

    #[test]
    fn a_window_that_cannot_be_destroyed_is_tried_again_then_shown_as_open_but_never_when_quitting()
    {
        let (mut flow, generation) = shown();
        flow.close_asked(generation);
        for _ in 0..DESTROY_RETRIES {
            assert_eq!(
                flow.reconcile(DialogSeen::Alive, true),
                DialogFix::DestroyAgain(generation)
            );
            assert_eq!(flow.phase(), DialogPhase::Closing { generation });
        }
        assert_eq!(
            flow.reconcile(DialogSeen::Alive, true),
            DialogFix::BackToOpen(generation)
        );
        assert_eq!(flow.phase(), DialogPhase::Open { generation });
        assert!(flow.blocks_operations(), "its window exists");
        // It can be closed again, and then goes.
        assert!(flow.close_asked(generation));
        assert_eq!(
            flow.reconcile(DialogSeen::Gone, false),
            DialogFix::Closed(generation)
        );
        // While quitting it is destroyed again and again, never shown as open.
        let (mut flow, generation) = shown();
        assert_eq!(flow.quit(), DialogQuit::Destroy(generation));
        for _ in 0..(DESTROY_RETRIES * 4) {
            assert_eq!(
                flow.reconcile(DialogSeen::Alive, true),
                DialogFix::DestroyAgain(generation)
            );
        }
        assert_eq!(flow.phase(), DialogPhase::Closing { generation });
        assert_eq!(
            flow.reconcile(DialogSeen::Gone, true),
            DialogFix::Closed(generation)
        );
        assert_eq!(flow.request(), DialogRequest::Quitting);
    }

    #[test]
    fn recovery_and_the_quit_never_show_a_dialog_after_the_quit() {
        // The quit came while the creation's report was lost: the window made is not the dialog
        // (the request is gone), and it is a stray the UI destroys, closing until it is gone.
        let (mut flow, generation) = scheduled();
        assert_eq!(flow.quit(), DialogQuit::Cancelled);
        assert_eq!(flow.reconcile(DialogSeen::Alive, true), DialogFix::Nothing);
        assert!(flow.stray(generation));
        assert_eq!(flow.phase(), DialogPhase::Closing { generation });
        assert!(flow.blocks_operations());
        assert_eq!(
            flow.reconcile(DialogSeen::Gone, true),
            DialogFix::Closed(generation)
        );
        // A creation lost while quitting is never scheduled again.
        let (mut flow, generation) = scheduled();
        flow.quitting = true;
        assert_eq!(flow.create_lost(generation), DialogFix::Dropped(generation));
        assert_eq!(flow.begin_create(true, true), None);
        // The window the phase is about is never a stray.
        let (mut flow, generation) = shown();
        assert!(!flow.stray(generation));
        assert!(flow.stray(generation + 7));
        assert_eq!(flow.phase(), DialogPhase::Open { generation });
    }

    #[test]
    fn a_lost_menu_notice_is_made_up_for_only_while_closing_and_for_the_same_ended_loop() {
        let mut watch = MenuCloseWatch::default();
        // Loop 1 ended, its notice lost: two ticks in a row settle it.
        assert!(!watch.tick(MenuStage::Closing, 1, 1));
        assert!(watch.tick(MenuStage::Closing, 1, 1));
        // A loop that runs (again) is never settled, however long it runs.
        let mut watch = MenuCloseWatch::default();
        assert!(!watch.tick(MenuStage::Closing, 1, 1));
        for _ in 0..10 {
            assert!(!watch.tick(MenuStage::Open, 2, 1));
        }
        // Its end starts the count again: never settled by the ticks of the earlier one.
        assert!(!watch.tick(MenuStage::Closing, 2, 2));
        assert!(watch.tick(MenuStage::Closing, 2, 2));
        // Another loop ended between two ticks: counted from its own end.
        let mut watch = MenuCloseWatch::default();
        assert!(!watch.tick(MenuStage::Closing, 3, 3));
        assert!(!watch.tick(MenuStage::Closing, 4, 4));
        assert!(watch.tick(MenuStage::Closing, 4, 4));
        // Closing but a loop has begun since (the stage not yet updated): not settled.
        let mut watch = MenuCloseWatch::default();
        for _ in 0..5 {
            assert!(!watch.tick(MenuStage::Closing, 5, 4));
        }
        // Closed: nothing to settle.
        for _ in 0..5 {
            assert!(!watch.tick(MenuStage::Closed, 5, 5));
        }
        // A notice names its loop: an earlier loop's late notice is not the latest one's.
        assert!(MenuCloseWatch::notice_is_current(4, 4));
        assert!(!MenuCloseWatch::notice_is_current(3, 4));
        assert!(!MenuCloseWatch::notice_is_current(5, 4));
        // And settling never closes a loop that runs: `settled` keeps it open.
        assert_eq!(MenuStage::Open.settled(), MenuStage::Open);
    }

    #[test]
    fn only_a_request_not_yet_scheduled_is_dropped_for_an_unconfirmable_menu_end() {
        let mut flow = DialogFlow::default();
        assert!(!flow.drop_waiting(), "nothing asked for");
        flow.request();
        assert!(flow.drop_waiting());
        assert_eq!(flow.phase(), DialogPhase::Closed);
        assert!(!flow.blocks_operations());
        let (mut flow, generation) = scheduled();
        assert!(!flow.drop_waiting(), "its creation is on its way");
        assert_eq!(
            flow.phase(),
            DialogPhase::Requested {
                scheduled: Some(generation)
            }
        );
        let (mut flow, _) = shown();
        assert!(!flow.drop_waiting());
        assert!(flow.blocks_operations());
    }

    #[test]
    fn nothing_is_reconciled_without_a_window_to_look_at() {
        let mut flow = DialogFlow::default();
        for seen in [
            DialogSeen::NotRun,
            DialogSeen::Running,
            DialogSeen::Alive,
            DialogSeen::Failed,
            DialogSeen::Gone,
        ] {
            assert_eq!(flow.reconcile(seen, true), DialogFix::Nothing);
            assert_eq!(flow.phase(), DialogPhase::Closed);
        }
        flow.request();
        for _ in 0..5 {
            assert_eq!(flow.reconcile(DialogSeen::NotRun, true), DialogFix::Nothing);
        }
        assert_eq!(flow.phase(), DialogPhase::Requested { scheduled: None });
        assert_eq!(flow.generation(), None);
    }
}
