//! Faults the tray's self-test injects into its own notification paths (Issue #105, Slice 2C-2,
//! review round 1): a posted message that is not delivered, a report that is lost, a Win32 call that
//! fails, an operations thread that panics. The paths under test are the product's own: each fault
//! point is one check at the place where the real call would fail.
//!
//! Nothing outside the self-test can arm a fault: `enable` is called by `ui::run` only for a
//! `--selftest` run (which itself needs an isolated registry), faults are armed only by the
//! self-test's own code, and nothing reads them from a file, the environment or the command line.
//! Without `enable` every check is one atomic load that says "no fault".

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// `PostMessageW` of the dialog's creation fails.
    CreatePostFail,
    /// The dialog's creation is posted, but the message never arrives (lost on the way).
    CreatePostLost,
    /// The dialog's window cannot be made.
    CreateWindowFail,
    /// The report that the window was made is lost.
    CreatedEventLost,
    /// The report that the window could not be made is lost.
    CreateFailedEventLost,
    /// `PostMessageW` of the dialog's destruction fails.
    DestroyPostFail,
    /// The dialog's destruction is posted, but the message never arrives.
    DestroyPostLost,
    /// `DestroyWindow` of the dialog fails (the window stays).
    DestroyWindowFail,
    /// The window's report that it was destroyed is lost.
    DestroyedEventLost,
    /// The wake-up posted to the UI thread is lost (the message stays in the channel).
    WakeLost,
    /// The quit thread's wake-up for its report and its next wake-ups are lost (arms `WakeLost`
    /// for `QUIT_WAKES_LOST` wake-ups, right then): the UI is woken late, by a later nudge.
    QuitDoneWakeLost,
    /// Every wake-up from the quit's report on is lost (arms `WakeLost` for good): the UI never
    /// learns of the report.
    QuitDoneWakesAllLost,
    /// `SetTimer` of the UI's watch timer fails.
    WatchTimerFail,
    /// The operations thread panics after its next operation, before it reports it.
    OperationPanic,
    /// The operations thread's start (the first run and the first reading) takes a while...
    StartSlow,
    /// ...and then panics before it reports anything.
    StartPanic,
    /// The first hop after a menu loop ended is posted and never arrives.
    MenuHop0Lost,
    /// `PostMessageW` of the first hop after a menu loop ended fails.
    MenuHop0Fail,
    /// The second hop is posted and never arrives.
    MenuHop1Lost,
    /// `PostMessageW` of the second hop fails.
    MenuHop1Fail,
    /// `SetTimer` of the watch over a menu loop's end fails.
    MenuWatchTimerFail,
    /// `PostMessageW` of a message kept while the UI was borrowed fails.
    DeferredPostFail,
    /// The settings dialog's update is posted, but the message never arrives (Slice 2C-3).
    RefreshPostLost,
    /// A real list selection changed, but its notice to the UI is lost (Slice 2C-6A R1-02).
    SelectionEventLost,
    /// One of the dialog's controls cannot be made (its window goes again, nothing leaks).
    ControlCreateFail,
    /// The dialog's font cannot be made (the stock GUI font is used, and never deleted).
    FontCreateFail,
    /// The operations thread's end notice (`Msg::ControllerEnded`) is never sent (review round 1:
    /// the watch timer finds the end by itself).
    ControllerEndedLost,
    /// The rename that puts a saved settings file in place fails (Slice 2C-4): the old file stays.
    SettingsReplaceFail,
    /// A save from the settings dialog waits in the operations thread, before it looks at the
    /// file, until the self-test lets it go (a latch, not a sleep).
    SaveSlow,
    /// The settings dialog's request to save is posted, but the message never arrives (the UI's
    /// watch timer finds the request waiting).
    SaveEventLost,
    /// The request to close the open file picker never reaches it (as with a box of its own the
    /// person must answer first): the quit's bound ends the tray.
    PickerCloseLost,
    /// A save is written, and its result is then not known (as after a rename that reported an
    /// error and a file that reads as neither the basis nor what was written).
    SaveUnknown,
    /// The page key the self-test posts is taken as pressed with Ctrl (a posted key carries no
    /// keyboard state; review round 2, R2-05).
    PageKeyCtrlHeld,
    /// The isolated Connect clipboard sink refuses a write.
    ConnectCopyFailed,
    /// The Access confirmation's note cannot be measured (as without a DC; R2-01).
    ConfirmNoteUnmeasured,
}

/// How many wake-ups `QuitDoneWakeLost` loses: the report's own and the first nudges.
pub const QUIT_WAKES_LOST: u32 = 5;

const COUNT: usize = 35;
/// `arm` with this many: the fault stays until `clear`.
pub const ALWAYS: u32 = u32::MAX;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ARMED: [AtomicU32; COUNT] = [const { AtomicU32::new(0) }; COUNT];
static TAKEN: [AtomicU32; COUNT] = [const { AtomicU32::new(0) }; COUNT];
static HELD: [AtomicBool; COUNT] = [const { AtomicBool::new(false) }; COUNT];

fn index(fault: Fault) -> usize {
    fault as usize
}

/// Allows faults in this process (a self-test run only).
pub fn enable() {
    ENABLED.store(true, Ordering::SeqCst);
}

/// Whether this is a self-test run that allows faults (and the self-test's other stand-ins).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// The next `times` checks of `fault` fail (`ALWAYS`: until `clear`). Nothing without `enable`.
pub fn arm(fault: Fault, times: u32) {
    if ENABLED.load(Ordering::SeqCst) {
        ARMED[index(fault)].store(times, Ordering::SeqCst);
    }
}

pub fn clear(fault: Fault) {
    ARMED[index(fault)].store(0, Ordering::SeqCst);
}

/// Whether this check fails (and counts it).
pub fn take(fault: Fault) -> bool {
    if !ENABLED.load(Ordering::SeqCst) {
        return false;
    }
    let armed = &ARMED[index(fault)];
    let mut left = armed.load(Ordering::SeqCst);
    let taken = loop {
        let next = match left {
            0 => break false,
            ALWAYS => break true,
            n => n - 1,
        };
        match armed.compare_exchange(left, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break true,
            Err(now) => left = now,
        }
    };
    if taken {
        TAKEN[index(fault)].fetch_add(1, Ordering::SeqCst);
    }
    taken
}

/// Holds the code that `pause_while_held(fault)` at its fault point until `release` (a latch, so
/// the self-test decides when a slow step ends instead of guessing with a sleep).
pub fn hold(fault: Fault) {
    if ENABLED.load(Ordering::SeqCst) {
        HELD[index(fault)].store(true, Ordering::SeqCst);
    }
}

pub fn release(fault: Fault) {
    HELD[index(fault)].store(false, Ordering::SeqCst);
}

/// Waits at a fault point while `fault` is held, at most `max`.
pub fn pause_while_held(fault: Fault, max: std::time::Duration) {
    let until = std::time::Instant::now() + max;
    while HELD[index(fault)].load(Ordering::SeqCst) && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// How often `fault` was injected (the self-test checks that its fault really happened).
pub fn taken(fault: Fault) -> u32 {
    TAKEN[index(fault)].load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_happens_only_when_enabled_and_armed_and_as_often_as_armed() {
        // The faults this test uses are not used by any other unit test.
        assert!(!take(Fault::StartSlow), "never armed");
        arm(Fault::StartSlow, 2);
        assert!(!take(Fault::StartSlow), "not enabled: arming does nothing");
        enable();
        arm(Fault::StartSlow, 2);
        assert!(take(Fault::StartSlow) && take(Fault::StartSlow));
        assert!(!take(Fault::StartSlow), "twice only");
        assert_eq!(taken(Fault::StartSlow), 2);
        arm(Fault::StartPanic, ALWAYS);
        for _ in 0..5 {
            assert!(take(Fault::StartPanic));
        }
        clear(Fault::StartPanic);
        assert!(!take(Fault::StartPanic));
        assert_eq!(
            index(Fault::ConfirmNoteUnmeasured),
            COUNT - 1,
            "every fault has its slot"
        );
        // A held fault point waits until it is released, and never longer than its bound.
        hold(Fault::DeferredPostFail);
        let started = std::time::Instant::now();
        pause_while_held(
            Fault::DeferredPostFail,
            std::time::Duration::from_millis(150),
        );
        assert!(started.elapsed() >= std::time::Duration::from_millis(150));
        release(Fault::DeferredPostFail);
        let started = std::time::Instant::now();
        pause_while_held(Fault::DeferredPostFail, std::time::Duration::from_secs(10));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
