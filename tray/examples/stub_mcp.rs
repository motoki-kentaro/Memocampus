//! A stand-in for `memocampus-mcp` for the tray's tests: it prints the same stderr lines the real
//! server prints, honours the same management channel, and misbehaves on request. It reads and
//! serves nothing.
//!
//! The mode is the first `--stub <mode>` argument, or, for the instance named by `--instance`, the
//! mode of a `--stub-mode-for <instance id>=<mode>` argument; the rest of the command line (the
//! settings' arguments, `--management-pipe-handle <n>`) is read as the real server reads it.
//!
//! Modes: `serve` (default), `refuse-vault`, `port-in-use`, `crash`, `hang` (serves, ignores a stop
//! request), `silent` (never says it listens), `idle` (no management channel needed: sleeps).
//!
//! A line is appended to the file named by `--stub-pid-file <path>` at each start: this process's
//! id (so a test finds the process it started without looking one up by name), whether it has a
//! console window or is attached to a console at all, the instance and the vault it was started
//! for, and the whole command line (Issue #105, Slice 2B: what the tray passed, checked by the
//! tests).
//!
//! Slice 2C-6B: the generation notice (`--generation-notice-handle <n>`, as the real server reads
//! it). `--stub-notice <mode>` says what this stand-in does with it, first thing (before it says it
//! listens, as the real server): `ok` (one notice, then the end closed), `none` (nothing, the end
//! kept open; the default), `close` (closed with nothing), `partial` (part of one, kept open),
//! `partial-close`, `excess` (one and a byte more), `twice`, `bad-version`, `bad-uuid` (upper
//! case), `keep` (one notice, the end kept open), `late` (one notice 700 ms later, from a thread),
//! `exit` (ends with code 101 before anything). The generation is `--stub-generation <g>`, or by
//! default one made from this process's id (`<pid as 8 hex digits>-0000-4000-8000-000000000000`),
//! so a test can tell which child said it. The line in the pid file also lists the pipe handles
//! this process holds at its start (`pipes=[..]`), its notice handle and its management handle: no
//! other pipe may be inherited.

#[cfg(windows)]
fn main() {
    use std::io::Write;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::ReadFile;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|at| args.get(at + 1))
            .cloned()
    };
    let notice_handle: Option<usize> =
        after("--generation-notice-handle").and_then(|h| h.parse().ok());
    if let Some(path) = after("--stub-pid-file") {
        use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
        // SAFETY: plain queries about this process's console; the list buffer is live.
        let (window, attached) = unsafe {
            let mut list = [0u32; 4];
            (
                !GetConsoleWindow().is_null(),
                GetConsoleProcessList(list.as_mut_ptr(), 4),
            )
        };
        // One line per start, so a test sees every launch of a restarted server. The line is one
        // write: several stand-ins (one per instance) start at the same moment and append to the
        // same file, and a line written in pieces could be interleaved with another's.
        let line = format!(
            "pid={} console_window={window} console_processes={attached} instance={} vault={:?} pipes={:?} notice={} management={} stderr={} args={:?}
",
            std::process::id(),
            after("--instance").unwrap_or_default(),
            after("--vault").unwrap_or_default(),
            pipe_handles(),
            notice_handle.unwrap_or(0),
            after("--management-pipe-handle").unwrap_or_default(),
            // SAFETY: a query of this process's own standard handle.
            unsafe {
                windows_sys::Win32::System::Console::GetStdHandle(
                    windows_sys::Win32::System::Console::STD_ERROR_HANDLE,
                )
            } as usize,
            args
        );
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
    let instance = after("--instance").unwrap_or_default();
    let own_mode = args
        .windows(2)
        .filter(|pair| pair[0] == "--stub-mode-for")
        .find_map(|pair| {
            pair[1]
                .split_once('=')
                .filter(|(id, _)| *id == instance)
                .map(|(_, mode)| mode.to_owned())
        });
    let mode = own_mode
        .or_else(|| after("--stub"))
        .unwrap_or_else(|| "serve".into());
    let say = |text: &str| {
        let mut err = std::io::stderr();
        let _ = writeln!(err, "memocampus-mcp: {text}");
        let _ = err.flush();
    };
    let generation = after("--stub-generation")
        .unwrap_or_else(|| format!("{:08x}-0000-4000-8000-000000000000", std::process::id()));
    if let Some(handle) = notice_handle {
        let notice = format!(
            "MCGEN/1 {generation}
"
        )
        .into_bytes();
        match after("--stub-notice").as_deref().unwrap_or("none") {
            "ok" => notify(handle, &notice, true),
            "close" => notify(handle, b"", true),
            "partial" => notify(handle, &notice[..20], false),
            "partial-close" => notify(handle, &notice[..20], true),
            "excess" => notify(handle, &[notice.as_slice(), b"x"].concat(), true),
            "twice" => notify(
                handle,
                &[notice.as_slice(), notice.as_slice()].concat(),
                true,
            ),
            "bad-version" => notify(handle, &notice.replace_prefix(b"MCGEN/2 "), true),
            "bad-uuid" => notify(
                handle,
                format!(
                    "MCGEN/1 {}
",
                    generation.to_uppercase().replace('0', "A")
                )
                .as_bytes(),
                true,
            ),
            "keep" => notify(handle, &notice, false),
            "late" => {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(700));
                    notify(handle, &notice, true);
                });
            }
            "exit" => std::process::exit(101),
            _ => {}
        }
    }
    match mode.as_str() {
        "refuse-vault" => {
            say("vault refused: vault_publication_pending");
            std::process::exit(2);
        }
        "port-in-use" => {
            say("cannot listen: address_in_use");
            std::process::exit(2);
        }
        "idle" => loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        },
        _ => {}
    }
    let port = after("--listen")
        .and_then(|a| a.rsplit(':').next().map(str::to_owned))
        .unwrap_or_else(|| "0".into());
    if mode != "silent" {
        say(&format!("listening on http://127.0.0.1:{port}/mcp"));
    }
    if mode == "crash" {
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::process::exit(101);
    }
    let handle: Option<usize> = after("--management-pipe-handle").and_then(|h| h.parse().ok());
    let Some(handle) = handle else {
        // No management channel: nothing can stop this but the tray's job object.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    };
    let mut byte = 0u8;
    let mut read = 0u32;
    // SAFETY: the inherited read end of the management pipe; `byte` and `read` are live.
    let ok = unsafe {
        ReadFile(
            handle as HANDLE,
            (&mut byte as *mut u8).cast(),
            1,
            &mut read,
            std::ptr::null_mut(),
        )
    };
    let reason = if ok != 0 && read == 1 && byte == b'S' {
        "management_stop"
    } else {
        "management_closed"
    };
    if mode == "hang" {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    say(&format!("stopped ({reason})"));
}

/// Writes `bytes` to the inherited notice handle, and closes it when `close`.
#[cfg(windows)]
fn notify(handle: usize, bytes: &[u8], close: bool) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    let mut written = 0u32;
    // SAFETY: the inherited write end; `bytes` and `written` are live for the call.
    unsafe {
        if !bytes.is_empty() {
            WriteFile(
                handle as HANDLE,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            );
        }
        if close {
            CloseHandle(handle as HANDLE);
        }
    }
}

/// The handle values of this process that are pipes (every value a handle table can hold up to a
/// generous bound; a value that is no handle fails the first query).
#[cfg(windows)]
fn pipe_handles() -> Vec<usize> {
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
    (1..=4096usize)
        .map(|n| n * 4)
        .filter(|&value| {
            let mut flags = 0u32;
            // SAFETY: queries of a handle value of this process; an invalid one fails.
            unsafe {
                GetHandleInformation(value as HANDLE, &mut flags) != 0
                    && GetFileType(value as HANDLE) == FILE_TYPE_PIPE
            }
        })
        .collect()
}

#[cfg(windows)]
trait ReplacePrefix {
    fn replace_prefix(&self, prefix: &[u8]) -> Vec<u8>;
}

#[cfg(windows)]
impl ReplacePrefix for Vec<u8> {
    fn replace_prefix(&self, prefix: &[u8]) -> Vec<u8> {
        [prefix, &self[prefix.len()..]].concat()
    }
}

#[cfg(not(windows))]
fn main() {}
