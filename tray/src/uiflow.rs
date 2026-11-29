//! Decisions of the UI thread that do not need Windows (Issue #105, Slice 2B, review round 2), so
//! that their abnormal paths are tested here: the stage of the menu's modal loop (NEW-4), the
//! quit's wait for an open menu to close (NEW-1) and what a controller report changes (NEW-5).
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
}
