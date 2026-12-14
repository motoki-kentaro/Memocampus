//! A stand-in for `memocampus-native-host.exe --mcp-admin`, for the tray's tests (Issue #105,
//! Slice 2C-5). It answers the administration protocol the way the host does, or misbehaves on
//! request. It reads no vault and no approval: what it "approves" is a marker file in the
//! application directory it was given (`MEMOCAMPUS_APP_DIR`), so a test can tell whether an
//! operation ran, how often, and what a later `status` sees.
//!
//! Arguments: `--mcp-admin` (required, first), then `--stub <mode>` and `--stub-record <file>`.
//! Each start appends one JSON line to the record file before anything else: this process's id,
//! its arguments, `MEMOCAMPUS_APP_DIR`, whether `MEMOCAMPUS_DB` is set, its current directory,
//! whether it has a console window, the type of each standard handle, and (once read) the request.
//!
//! Modes: `answer` (default: a valid answer), `apply-then-crash` (makes the change, then ends
//! without an answer), `no-read` (never reads stdin; sleeps), `hold-stdout` (answers, keeps stdout
//! open, sleeps), `linger` (answers, closes stdout, sleeps), `flood-stdout`, `flood-stderr` (then
//! answers), `cut` (half an answer, exit 0), `crash-midway` (half an answer, exit 101), `wrong-id`,
//! `wrong-op`, `wrong-instance`, `two-values`, `exit-mismatch`, `slow` (5 s, then answers),
//! `grandchild` (starts a copy of itself that sleeps holding stdout, then answers and exits).

#[cfg(windows)]
fn main() {
    use std::io::{Read, Write};
    use std::time::Duration;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|at| args.get(at + 1))
            .cloned()
    };
    let mode = after("--stub")
        .or_else(|| std::env::var("MEMOCAMPUS_STUB_ADMIN_MODE").ok())
        .unwrap_or_else(|| "answer".into());
    let record =
        after("--stub-record").or_else(|| std::env::var("MEMOCAMPUS_STUB_ADMIN_RECORD").ok());
    let app = std::env::var_os("MEMOCAMPUS_APP_DIR").map(std::path::PathBuf::from);
    let note = |line: serde_json::Value| {
        if let Some(path) = &record {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                // Format the complete record before touching the file. A Job Object may end this
                // stub at any instruction; keeping serialization out of write_fmt prevents a
                // multi-write partial JSON line from racing that termination.
                if let Ok(mut bytes) = serde_json::to_vec(&line) {
                    bytes.push(b'\n');
                    let _ = file.write_all(&bytes).and_then(|()| file.flush());
                }
            }
        }
    };
    let handle_type = |which| {
        use windows_sys::Win32::Storage::FileSystem::GetFileType;
        use windows_sys::Win32::System::Console::GetStdHandle;
        // SAFETY: plain queries of this process's standard handles.
        unsafe {
            let handle = GetStdHandle(which);
            if handle.is_null() {
                0
            } else {
                GetFileType(handle)
            }
        }
    };
    {
        use windows_sys::Win32::System::Console::{
            GetConsoleWindow, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        // SAFETY: a plain query about this process's console.
        let window = unsafe { !GetConsoleWindow().is_null() };
        note(serde_json::json!({
            "event": "start",
            "pid": std::process::id(),
            "args": args,
            "appDir": app.as_ref().map(|dir| dir.to_string_lossy().into_owned()),
            "dbSet": std::env::var_os("MEMOCAMPUS_DB").is_some(),
            "cwd": std::env::current_dir().ok().map(|dir| dir.to_string_lossy().into_owned()),
            "consoleWindow": window,
            "stdin": handle_type(STD_INPUT_HANDLE),
            "stdout": handle_type(STD_OUTPUT_HANDLE),
            "stderr": handle_type(STD_ERROR_HANDLE),
        }));
    }
    if args.first().map(String::as_str) != Some("--mcp-admin") {
        std::process::exit(2);
    }
    let sleep_forever = || loop {
        std::thread::sleep(Duration::from_secs(60));
    };
    if mode == "no-read" {
        sleep_forever();
    }
    if mode == "grandchild-sleeper" {
        sleep_forever();
    }
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    let request: serde_json::Value = serde_json::from_slice(&input).unwrap_or_default();
    note(serde_json::json!({ "event": "request", "pid": std::process::id(), "request": request }));
    let text = |key: &str| request[key].as_str().unwrap_or_default().to_owned();
    let (id, op, instance) = (text("requestId"), text("op"), text("instanceId"));
    let mode = if op == "grant" {
        std::env::var("MEMOCAMPUS_STUB_ADMIN_GRANT_MODE").unwrap_or(mode)
    } else {
        mode
    };
    let marker = app
        .as_ref()
        .map(|dir| dir.join(format!("stub-approved-{instance}")));
    const GEN: &str = "3b241101-e2bb-4255-8caf-4136c566a962";
    // The change itself, as the host's writers would make it.
    let apply = || {
        if let Some(marker) = &marker {
            match op.as_str() {
                "grant" => {
                    let _ = std::fs::create_dir_all(marker.parent().unwrap());
                    let count = std::fs::read_to_string(marker)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok())
                        .unwrap_or(0);
                    let _ = std::fs::write(marker, (count + 1).to_string());
                }
                "revoke" | "forget" => {
                    let _ = std::fs::remove_file(marker);
                }
                _ => {}
            }
        }
    };
    let approved = || marker.as_ref().is_some_and(|marker| marker.exists());
    let mut answer = serde_json::json!({
        "version": 1, "requestId": id, "op": op, "instanceId": instance, "outcome": "ok",
    });
    match op.as_str() {
        "status" => {
            answer["status"] = if approved() {
                let relation = if marker
                    .as_ref()
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .as_deref()
                    == Some("other-target")
                {
                    "other_target"
                } else {
                    "this_target"
                };
                serde_json::json!({ "approval": relation, "generation": GEN, "mode": "plain", "target": "present" })
            } else {
                serde_json::json!({ "approval": "none", "target": "present" })
            }
        }
        "grant" => {
            answer["approval"] = serde_json::json!({ "generation": GEN, "mode": "plain" });
            answer["effects"] = serde_json::json!({ "approval": "recorded" });
        }
        "revoke" => {
            answer["effects"] = serde_json::json!({
                "approval": if approved() { "removed" } else { "none" }, "credentials": "removed",
            });
        }
        "forget" => {
            answer["effects"] = serde_json::json!({
                "approval": if approved() { "removed" } else { "none" }, "instanceDir": "removed",
            });
        }
        "read_token" if approved() => {
            std::thread::sleep(Duration::from_millis(350));
            let renewed = app
                .as_ref()
                .is_some_and(|dir| dir.join(format!("stub-regenerated-{instance}")).exists());
            answer["token"] = serde_json::json!({
                "generation": GEN, "bearerToken": if renewed { "b".repeat(64) } else { "a".repeat(64) }
            });
        }
        "regenerate_token" if approved() && text("generation") == GEN => {
            std::fs::write(
                app.as_ref()
                    .unwrap()
                    .join(format!("stub-regenerated-{instance}")),
                "",
            )
            .unwrap();
        }
        _ => {
            answer = serde_json::json!({
                "version": 1, "requestId": id, "op": null, "instanceId": null,
                "outcome": "invalid", "error": "operation_unknown",
            });
        }
    }
    let mut exit = if answer["outcome"] == "ok" { 0 } else { 10 };
    match mode.as_str() {
        "wrong-id" => answer["requestId"] = format!("{id}0").into(),
        "wrong-op" => answer["op"] = "forget".into(),
        "wrong-instance" => answer["instanceId"] = "7c9e6679-7425-40de-944b-e07fc1f90ae7".into(),
        "exit-mismatch" => exit = 11,
        _ => {}
    }
    apply();
    let bytes = answer.to_string().into_bytes();
    let mut stdout = std::io::stdout().lock();
    match mode.as_str() {
        "apply-then-crash" => std::process::exit(101),
        "slow" => std::thread::sleep(Duration::from_secs(5)),
        "flood-stdout" => {
            let chunk = vec![b' '; 64 * 1024];
            for _ in 0..64 {
                if stdout.write_all(&chunk).is_err() {
                    break;
                }
            }
            sleep_forever();
        }
        "flood-stderr" => {
            let chunk = vec![b'e'; 64 * 1024];
            let mut stderr = std::io::stderr().lock();
            for _ in 0..256 {
                let _ = stderr.write_all(&chunk);
            }
        }
        "cut" | "crash-midway" => {
            let _ = stdout.write_all(&bytes[..bytes.len() / 2]);
            let _ = stdout.flush();
            std::process::exit(if mode == "cut" { 0 } else { 101 });
        }
        "two-values" => {
            let _ = stdout.write_all(&bytes);
        }
        "grandchild" => {
            // A copy of itself that inherits stdout and sleeps: the pipe stays open after this
            // process has answered and ended.
            let me = std::env::current_exe().unwrap();
            let child = std::process::Command::new(me)
                .args(["--mcp-admin", "--stub", "grandchild-sleeper"])
                .args(
                    record
                        .iter()
                        .flat_map(|r| ["--stub-record".to_owned(), r.clone()]),
                )
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            note(serde_json::json!({ "event": "grandchild", "pid": child.id() }));
            // Deliberately never waited for: it is meant to outlive this process.
            std::mem::forget(child);
        }
        _ => {}
    }
    let _ = stdout.write_all(&bytes);
    let _ = stdout.flush();
    match mode.as_str() {
        "hold-stdout" => sleep_forever(),
        "linger" => {
            drop(stdout);
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
            // SAFETY: closes this process's own stdout handle, which nothing uses any more.
            unsafe { CloseHandle(GetStdHandle(STD_OUTPUT_HANDLE)) };
            sleep_forever();
        }
        _ => {}
    }
    note(serde_json::json!({ "event": "exit", "pid": std::process::id(), "code": exit }));
    std::process::exit(exit);
}

#[cfg(not(windows))]
fn main() {}
