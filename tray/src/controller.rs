//! The tray's own operations — everything that is not "start/stop a server" — on a thread that is
//! not the UI thread: the logon auto-start setting and its registration, reading the settings file
//! (at start and on "reload"), and opening the settings file and the log folder. File and registry
//! access happens here, never in the message loop.
//!
//! Rules: a settings file that cannot be used is never overwritten (not by a toggle, not by a
//! reload); the registry is changed first and read back, and the settings are saved after, with the
//! registry put back to its exact previous value (absent, or the same text) if the save fails, and
//! the put-back is read back too: if it fails the state is reported as inconsistent, never as
//! undone; nothing is started or restarted by a settings change. The toggle changes only
//! `autostart` in the file as it is on disk, so an edit of the instances that was not reloaded yet
//! is neither lost nor taken into force by it.
//!
//! Each reading of the file is published with a new `revision`: the instances of a valid file are
//! then taken by the instance manager (`manager`), and a file that cannot be used is reported there,
//! changing no instance. Nothing else applies instances.

use crate::autostart::{self, Autostart, RunRegistry};
use crate::settings::{self, Settings};
use crate::view::Action;
use std::io;
use std::path::{Path, PathBuf};

/// Opens a file or folder with its default application (Explorer, the user's editor).
pub trait Opener: Send {
    fn open(&mut self, path: &Path) -> io::Result<()>;
}

/// Why the last operation failed. A fixed code, never text: the view says it in the user's language
/// (Issue #78), and nothing compares texts to learn what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpError {
    /// The Run value cannot be read, so it was not changed (it could not be restored).
    AutostartUnreadable,
    /// A registry change could not be undone: the setting and the Run value disagree.
    RegistryInconsistent,
    /// The settings could not be saved; the registry change before it was undone and verified.
    SaveFailedUndone,
    AutostartRegisterFailed,
    SettingsCreateFailed,
    /// The settings file is invalid, so a toggle did not change it.
    SettingsInvalidNoChange,
    AutostartChangeFailed,
    AutostartRepairFailed,
    SettingsOpenFailed,
    LogsMissing,
    LogsOpenFailed,
    /// A copy to the clipboard failed (reported by the UI thread, which does the copying).
    CopyFailed,
}

/// What the UI needs from the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerState {
    /// The last valid settings: the ones in force. `None` when there has never been a valid file
    /// (a missing file counts as valid: no instance).
    pub settings: Option<Settings>,
    /// Bumped at every reading of the file (valid or not): the UI hands each new reading to the
    /// instance manager once, and nothing else.
    pub revision: u64,
    pub autostart_setting: bool,
    pub autostart: Autostart,
    /// A fixed code when the settings file cannot be used (the last valid settings stay in force).
    pub settings_invalid: Option<String>,
    /// A registry change could not be undone after its settings save failed: the logon entry and
    /// the setting disagree. Cleared by the next change that succeeds.
    pub registry_inconsistent: bool,
    pub last_error: Option<OpError>,
}

pub struct Controller {
    app_dir: PathBuf,
    exe: PathBuf,
    registry: Box<dyn RunRegistry + Send>,
    opener: Box<dyn Opener>,
    /// The last valid settings: the ones in force. `None` when there has never been a valid file
    /// (a missing file counts as valid: the defaults).
    settings: Option<Settings>,
    invalid: Option<String>,
    revision: u64,
    autostart: Autostart,
    registry_inconsistent: bool,
    last_error: Option<OpError>,
}

impl Controller {
    pub fn new(
        app_dir: PathBuf,
        exe: PathBuf,
        registry: Box<dyn RunRegistry + Send>,
        opener: Box<dyn Opener>,
    ) -> Self {
        let mut controller = Self {
            app_dir,
            exe,
            registry,
            opener,
            settings: None,
            invalid: None,
            revision: 0,
            autostart: Autostart::Unreadable,
            registry_inconsistent: false,
            last_error: None,
        };
        controller.load();
        controller.autostart = autostart::status(controller.registry.as_ref(), &controller.exe);
        controller
    }

    fn load(&mut self) {
        self.revision += 1;
        match settings::load(&self.app_dir) {
            Ok(settings) => {
                self.settings = Some(settings);
                self.invalid = None;
            }
            // The previous valid settings (or none) stay; the file is not touched.
            Err(error) => self.invalid = Some(error.code()),
        }
    }

    pub fn state(&self) -> ControllerState {
        ControllerState {
            settings: self.settings.clone(),
            revision: self.revision,
            autostart_setting: self
                .settings
                .as_ref()
                .map_or(Settings::default().autostart, |s| s.autostart),
            autostart: self.autostart,
            settings_invalid: self.invalid.clone(),
            registry_inconsistent: self.registry_inconsistent,
            last_error: self.last_error,
        }
    }

    fn fail(&mut self, error: OpError) {
        self.last_error = Some(error);
    }

    fn refresh_autostart(&mut self) {
        self.autostart = autostart::status(self.registry.as_ref(), &self.exe);
    }

    /// Changes the Run value to on or off. Returns the exact value it had before (for a restore),
    /// or `Err` after reporting why nothing was changed. If the change itself fails half way, the
    /// previous value is put back here; if even that fails the state is reported as inconsistent.
    fn change_registry(&mut self, enable: bool, failure: OpError) -> Result<Option<String>, ()> {
        // What cannot be read cannot be restored, so nothing is changed.
        let Ok(before) = self.registry.run_value() else {
            self.refresh_autostart();
            self.fail(OpError::AutostartUnreadable);
            return Err(());
        };
        let changed = if enable {
            autostart::enable(self.registry.as_ref(), &self.exe)
        } else {
            autostart::disable(self.registry.as_ref(), &self.exe)
        };
        if changed.is_ok() {
            return Ok(before);
        }
        // A failure may still have changed something (a write that did not read back): look.
        if self.registry.run_value().ok().as_ref() != Some(&before) && !self.restore(&before) {
            self.mark_inconsistent();
            return Err(());
        }
        self.refresh_autostart();
        self.fail(failure);
        Err(())
    }

    /// Puts the Run value back exactly as it was (absent, or the same text), and reads it back.
    fn restore(&self, before: &Option<String>) -> bool {
        let done = match before {
            None => self.registry.delete_run_value(),
            Some(value) => self.registry.set_run_value(value),
        };
        done.is_ok() && matches!(self.registry.run_value(), Ok(now) if now == *before)
    }

    fn mark_inconsistent(&mut self) {
        self.registry_inconsistent = true;
        self.refresh_autostart();
        self.fail(OpError::RegistryInconsistent);
    }

    /// The settings could not be saved after the registry was changed: undo the registry change.
    /// Only a verified restore may say "undone".
    fn undo_after_failed_save(&mut self, before: &Option<String>) {
        if self.restore(before) {
            self.refresh_autostart();
            self.fail(OpError::SaveFailedUndone);
        } else {
            self.mark_inconsistent();
        }
    }

    /// The first start of a normal (not test) tray: the settings file does not exist yet, so the
    /// defaults apply — and the default is "start at logon". Registers it and writes the file, once;
    /// if the file cannot be written the registration is undone, so the two stay in step. Never
    /// called for an isolated, read-only or test run.
    pub fn first_run(&mut self) {
        if settings::path(&self.app_dir).exists() {
            return;
        }
        let defaults = Settings::default();
        let before = if defaults.autostart {
            match self.change_registry(true, OpError::AutostartRegisterFailed) {
                Ok(before) => Some(before),
                // Nothing was saved either, so the next start tries again.
                Err(()) => return,
            }
        } else {
            None
        };
        if settings::save(&self.app_dir, &defaults).is_err() {
            match before {
                Some(before) => self.undo_after_failed_save(&before),
                None => self.fail(OpError::SettingsCreateFailed),
            }
            return;
        }
        self.registry_inconsistent = false;
        self.load();
        self.refresh_autostart();
    }

    /// The file as it is on disk now, to change one field of it: `None` (and said so) when it, or
    /// the last reading of it, cannot be used.
    fn settings_for_change(&mut self) -> Option<Settings> {
        if self.invalid.is_some() {
            self.fail(OpError::SettingsInvalidNoChange);
            return None;
        }
        match settings::load(&self.app_dir) {
            Ok(on_disk) => Some(on_disk),
            Err(_) => {
                self.fail(OpError::SettingsInvalidNoChange);
                None
            }
        }
    }

    /// Turns the tray's own start at logon on or off: the registry, then `autostart` in the file.
    /// Nothing else in the file changes, and the instances in force are not touched.
    pub fn toggle_autostart(&mut self) {
        let Some(mut next) = self.settings_for_change() else {
            return;
        };
        let wanted = !self
            .settings
            .as_ref()
            .map_or(Settings::default().autostart, |s| s.autostart);
        next.autostart = wanted;
        let Ok(before) = self.change_registry(wanted, OpError::AutostartChangeFailed) else {
            return;
        };
        if settings::save(&self.app_dir, &next).is_err() {
            self.undo_after_failed_save(&before);
            return;
        }
        match &mut self.settings {
            Some(in_force) => in_force.autostart = wanted,
            None => self.settings = Some(next),
        }
        self.last_error = None;
        self.registry_inconsistent = false;
        self.refresh_autostart();
    }

    /// The user asked to point the Run value at this executable (it was moved). Only when the
    /// value is registered for another path: nothing else is ever rewritten.
    pub fn repair_autostart(&mut self) {
        self.refresh_autostart();
        if !matches!(self.autostart, Autostart::PathMismatch(_)) {
            return;
        }
        if self
            .change_registry(true, OpError::AutostartRepairFailed)
            .is_ok()
        {
            self.last_error = None;
            self.registry_inconsistent = false;
        }
        self.refresh_autostart();
    }

    /// One operation from the menu. The write operations are finished (saved, or restored and
    /// verified) before this returns: nothing here is interrupted half way.
    pub fn perform(&mut self, action: Action) {
        match action {
            Action::ToggleAutostart => self.toggle_autostart(),
            Action::RepairAutostart => self.repair_autostart(),
            Action::OpenSettings => self.open_settings(),
            Action::Reload => self.reload(),
            Action::OpenLogs => self.open_logs(),
            Action::StartAll | Action::StopAll | Action::Quit | Action::OpenSettingsDialog => {}
        }
    }

    pub fn reload(&mut self) {
        self.load();
        self.refresh_autostart();
        if self.invalid.is_none() {
            self.last_error = None;
        }
    }

    pub fn open_settings(&mut self) {
        let file = settings::path(&self.app_dir);
        if !file.exists() {
            // Only a file that does not exist is created (with the defaults) so there is one to edit.
            if settings::save(&self.app_dir, &Settings::default()).is_err() {
                return self.fail(OpError::SettingsCreateFailed);
            }
            self.load();
        }
        // An invalid file is opened as it is, for the user to fix.
        match self.opener.open(&file) {
            Ok(()) => self.last_error = None,
            Err(_) => self.fail(OpError::SettingsOpenFailed),
        }
    }

    pub fn open_logs(&mut self) {
        let logs = self.app_dir.join("logs");
        if !logs.is_dir() {
            return self.fail(OpError::LogsMissing);
        }
        match self.opener.open(&logs) {
            Ok(()) => self.last_error = None,
            Err(_) => self.fail(OpError::LogsOpenFailed),
        }
    }

    /// The error of the settings file as a code, for the log.
    pub fn settings_error_code(&self) -> Option<&str> {
        self.invalid.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autostart::{Approval, RunRegistry};
    use std::fs;
    use std::sync::{Arc, Mutex as StdMutex};

    /// `Controller` needs `Send`; a registry shared with the test is wrapped in a mutex. Faults can
    /// be injected per operation: the Nth write (set or delete) fails, the Nth read lies.
    /// The read with this number (counted from 1) returns this value instead of the truth.
    type Lie = (usize, Option<String>);

    #[derive(Default, Clone)]
    struct Shared {
        value: Arc<StdMutex<Option<String>>>,
        approved: Arc<StdMutex<Option<Vec<u8>>>>,
        fail_writes: Arc<StdMutex<bool>>,
        writes: Arc<StdMutex<usize>>,
        failing_writes: Arc<StdMutex<Vec<usize>>>,
        reads: Arc<StdMutex<usize>>,
        lying_reads: Arc<StdMutex<Vec<Lie>>>,
        /// Another application's entry: nothing here may ever touch it.
        other: Arc<StdMutex<Option<String>>>,
    }
    impl Shared {
        /// The `n`th write from now on fails (1 = the next).
        fn fail_write(&self, n: usize) {
            let at = *self.writes.lock().unwrap() + n;
            self.failing_writes.lock().unwrap().push(at);
        }
        /// The `n`th read from now on returns `value` instead of the truth (1 = the next).
        fn lie_on_read(&self, n: usize, value: Option<&str>) {
            let at = *self.reads.lock().unwrap() + n;
            self.lying_reads
                .lock()
                .unwrap()
                .push((at, value.map(str::to_owned)));
        }
        fn write_fails(&self) -> bool {
            let mut writes = self.writes.lock().unwrap();
            *writes += 1;
            *self.fail_writes.lock().unwrap()
                || self.failing_writes.lock().unwrap().contains(&*writes)
        }
    }
    impl RunRegistry for Shared {
        fn run_value(&self) -> io::Result<Option<String>> {
            let mut reads = self.reads.lock().unwrap();
            *reads += 1;
            if let Some((_, lie)) = self
                .lying_reads
                .lock()
                .unwrap()
                .iter()
                .find(|(at, _)| at == &*reads)
            {
                return Ok(lie.clone());
            }
            Ok(self.value.lock().unwrap().clone())
        }
        fn set_run_value(&self, value: &str) -> io::Result<()> {
            if self.write_fails() {
                return Err(io::Error::other("write"));
            }
            *self.value.lock().unwrap() = Some(value.to_owned());
            Ok(())
        }
        fn delete_run_value(&self) -> io::Result<()> {
            if self.write_fails() {
                return Err(io::Error::other("delete"));
            }
            *self.value.lock().unwrap() = None;
            Ok(())
        }
        fn approved_bytes(&self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.approved.lock().unwrap().clone())
        }
    }

    #[derive(Clone, Default)]
    struct Opened(Arc<StdMutex<Vec<PathBuf>>>);
    impl Opener for Opened {
        fn open(&mut self, path: &Path) -> io::Result<()> {
            self.0.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
    }

    struct Rig {
        dir: PathBuf,
        registry: Shared,
        opened: Opened,
        controller: Controller,
    }
    impl Drop for Rig {
        fn drop(&mut self) {
            mend_the_settings_file(self);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn exe() -> PathBuf {
        PathBuf::from(r"C:\Program Files\Memocampus\memocampus-tray.exe")
    }

    fn rig(name: &str) -> Rig {
        let dir = std::env::temp_dir().join(format!(
            "memocampus-controller-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let registry = Shared::default();
        let opened = Opened::default();
        let controller = Controller::new(
            dir.clone(),
            exe(),
            Box::new(registry.clone()),
            Box::new(opened.clone()),
        );
        Rig {
            dir,
            registry,
            opened,
            controller,
        }
    }

    fn write_settings(rig: &Rig, settings: &Settings) {
        fs::write(
            settings::path(&rig.dir),
            serde_json::to_vec_pretty(settings).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn without_a_file_the_defaults_are_shown_and_nothing_is_written_or_registered() {
        let rig = rig("fresh");
        let state = rig.controller.state();
        let in_force = state.settings.clone().unwrap();
        assert!(in_force.instances.is_empty(), "no instance is made up");
        assert!(state.autostart_setting);
        assert_eq!(state.autostart, Autostart::NotRegistered);
        assert!(
            !settings::path(&rig.dir).exists(),
            "looking creates nothing"
        );
        assert!(rig.registry.value.lock().unwrap().is_none());
    }

    #[test]
    fn the_first_normal_run_registers_the_default_and_writes_the_file_once() {
        let mut rig = rig("first");
        rig.controller.first_run();
        assert!(settings::path(&rig.dir).exists());
        assert_eq!(
            rig.controller.state().autostart,
            Autostart::Registered(Approval::Enabled)
        );
        // A second time changes nothing, even if the user has since turned it off.
        rig.controller.toggle_autostart();
        assert_eq!(rig.controller.state().autostart, Autostart::NotRegistered);
        rig.controller.first_run();
        assert_eq!(rig.controller.state().autostart, Autostart::NotRegistered);
    }

    #[test]
    fn toggling_auto_start_changes_the_registry_and_the_file_together() {
        let mut rig = rig("toggle");
        write_settings(
            &rig,
            &Settings {
                autostart: false,
                ..Settings::default()
            },
        );
        rig.controller.reload();
        assert!(!rig.controller.state().autostart_setting);
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(state.autostart_setting);
        assert_eq!(state.autostart, Autostart::Registered(Approval::Enabled));
        assert!(settings::load(&rig.dir).unwrap().autostart);
        assert_eq!(
            rig.registry.value.lock().unwrap().as_deref(),
            Some("\"C:\\Program Files\\Memocampus\\memocampus-tray.exe\"")
        );
        rig.controller.toggle_autostart();
        assert!(!settings::load(&rig.dir).unwrap().autostart);
        assert!(rig.registry.value.lock().unwrap().is_none());
        assert_eq!(rig.controller.state().last_error, None);
    }

    #[test]
    fn a_registry_failure_changes_nothing_and_is_reported() {
        let mut rig = rig("regfail");
        write_settings(
            &rig,
            &Settings {
                autostart: false,
                ..Settings::default()
            },
        );
        rig.controller.reload();
        *rig.registry.fail_writes.lock().unwrap() = true;
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(!state.autostart_setting, "the setting did not change");
        assert!(!settings::load(&rig.dir).unwrap().autostart);
        assert!(state.last_error.is_some());
    }

    #[test]
    fn a_failed_save_puts_the_registry_back() {
        let mut rig = rig("savefail");
        write_settings(
            &rig,
            &Settings {
                autostart: false,
                ..Settings::default()
            },
        );
        rig.controller.reload();
        // The file turns into something the tray will not overwrite, behind the controller's back.
        fs::write(settings::path(&rig.dir), "{\"version\":2}").unwrap();
        rig.controller.toggle_autostart();
        assert!(
            rig.registry.value.lock().unwrap().is_none(),
            "registered, then undone"
        );
        assert!(rig.controller.state().last_error.is_some());
        assert_eq!(
            fs::read_to_string(settings::path(&rig.dir)).unwrap(),
            "{\"version\":2}"
        );
    }

    #[test]
    fn an_invalid_file_is_never_overwritten_by_a_toggle_or_a_reload() {
        let mut rig = rig("invalid");
        fs::write(settings::path(&rig.dir), "{ not json").unwrap();
        rig.controller.reload();
        let state = rig.controller.state();
        assert_eq!(
            state.settings_invalid.as_deref(),
            Some("settings_invalid_json")
        );
        rig.controller.toggle_autostart();
        assert_eq!(
            fs::read_to_string(settings::path(&rig.dir)).unwrap(),
            "{ not json"
        );
        assert!(
            rig.registry.value.lock().unwrap().is_none(),
            "no registry change either"
        );
        assert!(rig.controller.state().last_error.is_some());
    }

    #[test]
    fn a_reload_keeps_the_previous_valid_settings_when_the_file_turns_invalid() {
        let mut rig = rig("reload");
        let port =
            |state: &ControllerState| state.settings.as_ref().unwrap().instances[0].listen_port;
        write_settings(&rig, &one_instance(9100));
        rig.controller.reload();
        assert_eq!(port(&rig.controller.state()), 9100);
        fs::write(settings::path(&rig.dir), "garbage").unwrap();
        rig.controller.reload();
        let state = rig.controller.state();
        assert_eq!(port(&state), 9100, "the last valid settings stay in force");
        assert!(state.settings_invalid.is_some());
        write_settings(&rig, &one_instance(9200));
        rig.controller.reload();
        let state = rig.controller.state();
        assert_eq!(port(&state), 9200);
        assert_eq!(state.settings_invalid, None);
    }

    #[test]
    fn a_moved_executable_is_repaired_only_when_asked() {
        let mut rig = rig("repair");
        *rig.registry.value.lock().unwrap() = Some("\"D:\\old\\memocampus-tray.exe\"".into());
        rig.controller.reload();
        assert_eq!(
            rig.controller.state().autostart,
            Autostart::PathMismatch(Approval::Enabled)
        );
        assert_eq!(
            rig.registry.value.lock().unwrap().as_deref(),
            Some("\"D:\\old\\memocampus-tray.exe\""),
            "starting and reloading do not rewrite it"
        );
        rig.controller.repair_autostart();
        assert_eq!(
            rig.controller.state().autostart,
            Autostart::Registered(Approval::Enabled)
        );
        // Not a mismatch: nothing to repair, nothing written.
        *rig.registry.value.lock().unwrap() = None;
        rig.controller.repair_autostart();
        assert!(rig.registry.value.lock().unwrap().is_none());
    }

    #[test]
    fn a_choice_made_in_windows_is_respected_when_toggling() {
        let mut rig = rig("windows");
        *rig.registry.approved.lock().unwrap() = Some(vec![3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        write_settings(
            &rig,
            &Settings {
                autostart: false,
                ..Settings::default()
            },
        );
        rig.controller.reload();
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(state.autostart_setting);
        assert_eq!(
            state.autostart,
            Autostart::Registered(Approval::DisabledByWindows)
        );
        assert_eq!(
            rig.registry.approved.lock().unwrap().as_deref(),
            Some(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..])
        );
    }

    #[test]
    fn the_settings_and_log_openers_create_only_what_is_missing_and_open_what_is_there() {
        let mut rig = rig("open");
        // No settings file: one with the defaults is created, then opened.
        rig.controller.open_settings();
        assert_eq!(settings::load(&rig.dir).unwrap(), Settings::default());
        assert_eq!(*rig.opened.0.lock().unwrap(), [settings::path(&rig.dir)]);
        // An invalid file is opened as it is.
        fs::write(settings::path(&rig.dir), "broken").unwrap();
        rig.controller.open_settings();
        assert_eq!(
            fs::read_to_string(settings::path(&rig.dir)).unwrap(),
            "broken"
        );
        assert_eq!(rig.opened.0.lock().unwrap().len(), 2);
        // No log folder yet: said, and nothing is created.
        rig.controller.open_logs();
        assert!(rig.controller.state().last_error.is_some());
        assert!(!rig.dir.join("logs").exists());
        fs::create_dir(rig.dir.join("logs")).unwrap();
        rig.controller.open_logs();
        assert_eq!(
            rig.opened.0.lock().unwrap().last(),
            Some(&rig.dir.join("logs"))
        );
        assert_eq!(rig.controller.state().last_error, None);
    }

    const OLD: &str = "\"D:\\old\\memocampus-tray.exe\"";
    const OURS: &str = "\"C:\\Program Files\\Memocampus\\memocampus-tray.exe\"";

    /// A rig whose settings file says `autostart` and whose Run value is `registry`.
    fn rig_with(name: &str, autostart: bool, registry: Option<&str>) -> Rig {
        let mut rig = rig(name);
        write_settings(
            &rig,
            &Settings {
                autostart,
                ..Settings::default()
            },
        );
        *rig.registry.value.lock().unwrap() = registry.map(str::to_owned);
        *rig.registry.other.lock().unwrap() = Some("other app".into());
        rig.controller.reload();
        rig
    }

    /// Makes the next save fail after the registry was changed: the file is still a valid one (the
    /// change reads it first), but it is read-only, so it cannot be replaced.
    fn break_the_settings_file(rig: &Rig) {
        let file = settings::path(&rig.dir);
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
    }

    fn mend_the_settings_file(rig: &Rig) {
        let file = settings::path(&rig.dir);
        if let Ok(metadata) = fs::metadata(&file) {
            let mut permissions = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(&file, permissions);
        }
    }

    fn untouched_other(rig: &Rig) {
        assert_eq!(
            rig.registry.other.lock().unwrap().as_deref(),
            Some("other app"),
            "another application's entry"
        );
    }

    #[test]
    fn a_failed_save_restores_the_exact_previous_value_not_a_fresh_registration() {
        // Registered for another path (an old location); the user switches it off; the save fails.
        let mut rig = rig_with("exact", true, Some(OLD));
        break_the_settings_file(&rig);
        rig.controller.toggle_autostart();
        assert_eq!(
            rig.registry.value.lock().unwrap().as_deref(),
            Some(OLD),
            "the old value is back, not this executable's"
        );
        let state = rig.controller.state();
        assert!(!state.registry_inconsistent);
        assert_eq!(state.last_error, Some(OpError::SaveFailedUndone));
        assert_eq!(
            state.autostart,
            Autostart::PathMismatch(Approval::Enabled),
            "re-read from the registry"
        );
        untouched_other(&rig);
    }

    #[test]
    fn a_failed_save_after_registering_returns_to_not_registered() {
        let mut rig = rig_with("fresh-reg", false, None);
        break_the_settings_file(&rig);
        rig.controller.toggle_autostart();
        assert_eq!(*rig.registry.value.lock().unwrap(), None);
        let state = rig.controller.state();
        assert!(!state.registry_inconsistent);
        assert_eq!(state.last_error, Some(OpError::SaveFailedUndone));
        assert_eq!(state.autostart, Autostart::NotRegistered);
        untouched_other(&rig);
    }

    #[test]
    fn a_failed_save_after_unregistering_puts_our_own_value_back() {
        let mut rig = rig_with("unreg", true, Some(OURS));
        break_the_settings_file(&rig);
        rig.controller.toggle_autostart();
        assert_eq!(rig.registry.value.lock().unwrap().as_deref(), Some(OURS));
        assert!(!rig.controller.state().registry_inconsistent);
    }

    #[test]
    fn a_restore_that_fails_is_reported_as_inconsistent_never_as_undone() {
        let mut rig = rig_with("restorefail", false, None);
        break_the_settings_file(&rig);
        // Write 1 registers, the save fails, write 2 (the restore) fails.
        rig.registry.fail_write(2);
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(state.registry_inconsistent);
        assert_eq!(state.last_error, Some(OpError::RegistryInconsistent));
        assert_eq!(
            rig.registry.value.lock().unwrap().as_deref(),
            Some(OURS),
            "the registration is still there: said so, not hidden"
        );
        assert_eq!(
            state.autostart,
            Autostart::Registered(Approval::Enabled),
            "the status shows the truth"
        );
        untouched_other(&rig);
    }

    #[test]
    fn a_restore_whose_read_back_disagrees_is_reported_as_inconsistent() {
        let mut rig = rig_with("restorelie", false, None);
        break_the_settings_file(&rig);
        // Reads in this toggle: 1 before, 2 the registration's read-back, 3 the restore's read-back.
        rig.registry.lie_on_read(3, Some("something else"));
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(state.registry_inconsistent);
        assert!(state
            .last_error
            .is_some_and(|e| e != OpError::SaveFailedUndone));
    }

    #[test]
    fn a_change_that_fails_leaves_the_previous_value_and_says_so() {
        let mut rig = rig_with("changefail", false, Some(OLD));
        rig.registry.fail_write(1);
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(!state.autostart_setting, "the setting did not change");
        assert_eq!(rig.registry.value.lock().unwrap().as_deref(), Some(OLD));
        assert!(state.last_error.is_some() && !state.registry_inconsistent);
        assert!(!settings::load(&rig.dir).unwrap().autostart);
        untouched_other(&rig);
    }

    #[test]
    fn a_registration_that_does_not_read_back_is_undone_and_if_that_fails_flagged() {
        // The write worked but the read-back says it is not there: the change is an error, and the
        // value that did get written is put back to what it was.
        let mut rig = rig_with("noreadback", false, None);
        rig.registry.lie_on_read(2, None);
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert_eq!(*rig.registry.value.lock().unwrap(), None);
        assert!(state.last_error.is_some() && !state.registry_inconsistent);
        assert!(!state.autostart_setting);

        // And when the put-back fails as well.
        let mut rig = rig_with("noreadback2", false, None);
        rig.registry.lie_on_read(2, None);
        rig.registry.fail_write(2);
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(state.registry_inconsistent);
        assert!(state
            .last_error
            .is_some_and(|e| e != OpError::SaveFailedUndone));
        assert!(!state.autostart_setting, "the setting still says off");
    }

    #[test]
    fn a_failed_first_run_save_undoes_the_registration() {
        // The application directory is a file: the settings file cannot be created.
        let mut rig = rig("firstfail");
        fs::remove_dir_all(&rig.dir).unwrap();
        fs::write(&rig.dir, "not a directory").unwrap();
        rig.controller.first_run();
        let state = rig.controller.state();
        let registered = rig.registry.value.lock().unwrap().clone();
        let _ = fs::remove_file(&rig.dir);
        fs::create_dir_all(&rig.dir).unwrap();
        assert_eq!(registered, None, "undone");
        assert!(!state.registry_inconsistent);
        assert_eq!(state.last_error, Some(OpError::SaveFailedUndone));
    }

    #[test]
    fn a_first_run_registration_that_fails_writes_no_settings_and_changes_nothing() {
        let mut rig = rig("firstregfail");
        rig.registry.fail_write(1);
        rig.controller.first_run();
        assert!(
            !settings::path(&rig.dir).exists(),
            "retried at the next start"
        );
        assert_eq!(*rig.registry.value.lock().unwrap(), None);
        assert!(rig.controller.state().last_error.is_some());
    }

    #[test]
    fn a_success_clears_an_earlier_inconsistency() {
        let mut rig = rig_with("heal", false, None);
        break_the_settings_file(&rig);
        rig.registry.fail_write(2);
        rig.controller.toggle_autostart();
        assert!(rig.controller.state().registry_inconsistent);
        // The user fixes the file and the registry value is still ours: toggling on now agrees.
        mend_the_settings_file(&rig);
        write_settings(
            &rig,
            &Settings {
                autostart: false,
                ..Settings::default()
            },
        );
        rig.controller.reload();
        rig.controller.toggle_autostart();
        let state = rig.controller.state();
        assert!(!state.registry_inconsistent && state.autostart_setting);
        assert_eq!(state.last_error, None);
    }

    fn one_instance(port: u16) -> Settings {
        Settings {
            instances: vec![settings::Instance {
                id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
                name: "Personal".into(),
                description: None,
                vault_path: r"C:\Vaults\p.sqlite3".into(),
                listen_port: port,
                allow_hosts: Vec::new(),
                server_autostart: true,
            }],
            ..Settings::default()
        }
    }

    #[test]
    fn every_reading_of_the_file_is_a_new_revision_and_a_toggle_is_not() {
        let mut rig = rig("revision");
        let first = rig.controller.state().revision;
        write_settings(&rig, &one_instance(9100));
        rig.controller.reload();
        let valid = rig.controller.state();
        assert!(valid.revision > first);
        assert_eq!(valid.settings, Some(one_instance(9100)));
        fs::write(settings::path(&rig.dir), "garbage").unwrap();
        rig.controller.reload();
        let invalid = rig.controller.state();
        assert!(
            invalid.revision > valid.revision,
            "an invalid reading is one too"
        );
        assert_eq!(
            invalid.settings,
            Some(one_instance(9100)),
            "the last valid settings stay in force"
        );
        write_settings(&rig, &one_instance(9100));
        rig.controller.reload();
        let revision = rig.controller.state().revision;
        rig.controller.toggle_autostart();
        assert_eq!(rig.controller.state().revision, revision);
    }

    #[test]
    fn the_toggle_keeps_an_unreloaded_edit_of_the_instances_and_takes_none_into_force() {
        let mut rig = rig("keepedit");
        write_settings(&rig, &one_instance(9100));
        rig.controller.reload();
        // The user edits the instances and has not reloaded yet.
        write_settings(&rig, &one_instance(9200));
        rig.controller.toggle_autostart();
        let on_disk = settings::load(&rig.dir).unwrap();
        assert_eq!(
            on_disk.instances,
            one_instance(9200).instances,
            "the edit is kept"
        );
        assert!(!on_disk.autostart, "and only autostart changed");
        let state = rig.controller.state();
        assert_eq!(
            state.settings.unwrap().instances,
            one_instance(9100).instances,
            "the instances in force change only by a reload"
        );
        assert!(!state.autostart_setting);
    }

    #[test]
    fn a_version_1_file_is_reported_and_never_rewritten_by_any_operation() {
        let mut rig = rig("legacy");
        let v1 = r#"{"version":1,"autostart":true,"server_autostart":true,"listen_port":8765,"allow_hosts":[],"vault_mode":"follow_active","pinned_vault_path":null}"#;
        fs::write(settings::path(&rig.dir), v1).unwrap();
        rig.controller.reload();
        let state = rig.controller.state();
        assert_eq!(
            state.settings_invalid.as_deref(),
            Some("settings_v1_needs_update")
        );
        rig.controller.first_run();
        rig.controller.toggle_autostart();
        rig.controller.open_settings();
        rig.controller.reload();
        assert_eq!(fs::read_to_string(settings::path(&rig.dir)).unwrap(), v1);
        assert!(rig.registry.value.lock().unwrap().is_none());
    }
}
