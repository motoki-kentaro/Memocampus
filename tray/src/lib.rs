//! `memocampus-tray`: the Windows tray application that keeps the Memocampus MCP server (the
//! existing `memocampus-mcp` executable, Streamable HTTP only) running, and manages it from outside.
//!
//! Issue #67, Slice 1 is the base: silent start, a management channel for a graceful stop, a job
//! object against orphans, the supervisor with its states, the settings file and the single-instance
//! guard. Slice 2 adds the tray icon and its menu (`ui`, `view`), the logon auto-start through the
//! per-user Run key (`autostart`) and the operations behind the menu (`controller`). Issue #78 puts
//! every text a person reads into a Japanese / English catalog (`i18n`).
//!
//! Issue #105, Slice 2B makes it manage several MCP server instances: `tray-settings.json` version 2
//! lists them (`settings`), one supervisor per instance id (`manager`), a submenu per instance and
//! one icon for all of them (`view`, `ui`).
//!
//! What this crate never does: read a vault, write `config.json`, `policy.json` or
//! `mcp-publications.json`, approve a vault, make or change a token, choose which vault is active,
//! publish anything, change the transport or the listen address beyond a loopback port, or stop a
//! process it did not start.

pub mod admin;
pub mod autostart;
pub mod classify;
pub mod connect;
pub mod controller;
pub mod deletions;
pub mod diag;
pub mod dialog_layout;
pub mod dialog_model;
pub mod draft;
pub mod fault;
pub mod i18n;
pub mod instance;
pub mod manager;
pub mod mode;
pub mod notice;
pub mod quit;
pub mod render;
pub mod settings;
pub mod state;
pub mod supervisor;
pub mod uiflow;
pub mod view;
pub mod wake;

#[cfg(windows)]
pub mod adminproc;
#[cfg(windows)]
pub mod cmdline;
#[cfg(windows)]
pub mod dialog;
#[cfg(windows)]
pub mod ui;
#[cfg(windows)]
pub mod winproc;

#[cfg(test)]
mod boundary {
    /// The code of a source file: without its tests and its comments.
    fn code(source: &str) -> String {
        let source = source
            .find("mod tests {")
            .map_or(source, |at| &source[..at]);
        source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    const SOURCES: [(&str, &str); 32] = [
        ("admin.rs", include_str!("admin.rs")),
        ("adminproc.rs", include_str!("adminproc.rs")),
        ("autostart.rs", include_str!("autostart.rs")),
        ("classify.rs", include_str!("classify.rs")),
        ("cmdline.rs", include_str!("cmdline.rs")),
        ("controller.rs", include_str!("controller.rs")),
        ("deletions.rs", include_str!("deletions.rs")),
        ("diag.rs", include_str!("diag.rs")),
        ("diag/audit.rs", include_str!("diag/audit.rs")),
        ("dialog.rs", include_str!("dialog.rs")),
        ("dialog_layout.rs", include_str!("dialog_layout.rs")),
        ("dialog_model.rs", include_str!("dialog_model.rs")),
        ("draft.rs", include_str!("draft.rs")),
        ("fault.rs", include_str!("fault.rs")),
        ("i18n.rs", include_str!("i18n.rs")),
        ("instance.rs", include_str!("instance.rs")),
        ("main.rs", include_str!("main.rs")),
        ("manager.rs", include_str!("manager.rs")),
        ("mode.rs", include_str!("mode.rs")),
        ("notice.rs", include_str!("notice.rs")),
        ("quit.rs", include_str!("quit.rs")),
        ("render.rs", include_str!("render.rs")),
        ("settings.rs", include_str!("settings.rs")),
        ("state.rs", include_str!("state.rs")),
        ("supervisor.rs", include_str!("supervisor.rs")),
        ("ui.rs", include_str!("ui.rs")),
        ("ui/gui_selftest.rs", include_str!("ui/gui_selftest.rs")),
        ("ui/edit_selftest.rs", include_str!("ui/edit_selftest.rs")),
        ("uiflow.rs", include_str!("uiflow.rs")),
        ("view.rs", include_str!("view.rs")),
        ("wake.rs", include_str!("wake.rs")),
        ("winproc.rs", include_str!("winproc.rs")),
    ];

    /// Issue #105, Slice 2B: an approval is the Native Host's (Slice 2A), a token the server's own.
    /// The tray writes neither, reads neither, deletes no directory and passes no token on a command
    /// line. (It links none of the code that could: no Native Host, no server; these names are a
    /// second layer.) An instance id is made in one place only: the settings dialog's Add
    /// (`draft::new_instance_id`, Slice 2C-4), checked below.
    #[test]
    fn the_tray_never_touches_an_approval_a_token_or_a_profiles_settings() {
        for (name, source) in SOURCES {
            let code = code(source);
            for banned in [
                "mcp-publications",
                "mcp_publication",
                "memocampus_native_host",
                "WriteHold",
                "ReadHold",
                "forget_instance",
                "withdraw_all",
                "revoke(",
                "grant(",
                "mcp-http-token",
                "--token",
                "config.json",
                "policy.json",
                "remove_dir_all",
                "new_v4",
                "Uuid",
            ] {
                assert!(!code.contains(banned), "{name}: {banned}");
            }
            // The token file is named only where its location is shown (never opened).
            if name != "view.rs" {
                assert!(!code.contains("http-token"), "{name}");
            }
        }
        // The view, the manager and the settings dialog's model and layout decide; they open no
        // file (Slice 2C-3: the dialog shows what the UI thread hands it, and reads nothing).
        for name in [
            "view.rs",
            "manager.rs",
            "dialog_model.rs",
            "dialog_layout.rs",
            "dialog.rs",
            "draft.rs",
        ] {
            let (_, source) = SOURCES.iter().find(|(n, _)| *n == name).unwrap();
            let code = code(source);
            assert!(!code.contains("fs::") && !code.contains("File::"), "{name}");
        }
        // Slice 2C-4: instance ids are made by the dialog's Add only, and the settings dialog
        // writes nothing itself (its saves are the operations thread's, `controller::save`).
        for (name, source) in SOURCES {
            let code = code(source);
            if name != "draft.rs" {
                assert!(!code.contains("fn new_instance_id"), "{name}");
            }
            if !["draft.rs", "dialog.rs"].contains(&name) {
                assert!(!code.contains("new_instance_id("), "{name}");
            }
        }
        for name in ["dialog.rs", "dialog_model.rs", "draft.rs"] {
            let (_, source) = SOURCES.iter().find(|(n, _)| *n == name).unwrap();
            let code = code(source);
            assert!(
                !code.contains("save_over(") && !code.contains("settings::save("),
                "{name}"
            );
        }
        // The UI thread hands a save to the operations thread (`Op::Save`); it writes nothing
        // itself (its self-tests edit the file as another program would, with `settings::save`).
        for name in ["ui.rs", "ui/gui_selftest.rs", "ui/edit_selftest.rs"] {
            let (_, source) = SOURCES.iter().find(|(n, _)| *n == name).unwrap();
            assert!(!code(source).contains("save_over("), "{name}");
        }
    }

    /// UAT-06-B2 (B2-03): the UI event diagnostics are an observation, orthogonal to the run's mode
    /// and to everything the tray does: the mode is decided without them, and they reach no
    /// registry, settings, instance, approval, token or process code.
    #[test]
    fn the_ui_event_diagnostics_change_no_mode_and_reach_nothing_the_tray_does() {
        let find = |name: &str| SOURCES.iter().find(|(n, _)| *n == name).unwrap().1;
        assert!(!code(find("mode.rs")).contains("diag"));
        let main = code(find("main.rs"));
        let decide = &main[main.find("mode::decide(&Flags {").unwrap()..];
        let decide = &decide[..decide.find("})").unwrap()];
        assert!(!decide.contains("diag"), "{decide}");
        let diag = code(find("diag.rs"));
        for banned in [
            "autostart",
            "Registry",
            "RegSet",
            "RegCreate",
            "settings::",
            "controller",
            "instance::",
            "admin_checked",
            "Op::",
            "AdminRequest",
            "read_token",
            "Command::new",
            "PostMessage",
            "SetWindowPos",
            "MoveWindow",
            "EnableWindow",
            "SetWindowsHookEx",
        ] {
            assert!(!diag.contains(banned), "diag.rs: {banned}");
        }
    }
}
