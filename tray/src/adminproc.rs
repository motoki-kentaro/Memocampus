//! Running `memocampus-native-host.exe --mcp-admin` for one request (Issue #105, Slice 2C-5).
//!
//! The same safety design as the MCP servers' start (`winproc`), each piece for this child alone:
//!
//! - **The executable beside the tray's**, by its full path (`exe_beside`): no `PATH` search, no
//!   current directory, no shell (`CreateProcessW` with the application name; no `cmd.exe`, no
//!   PowerShell). The command line is that path and `--mcp-admin`, nothing of the request: the
//!   request (the vault path with it) goes over stdin.
//! - **Silent**: `DETACHED_PROCESS`, no console at all.
//! - **Only the intended handles**: `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` names exactly three: the
//!   read end of the stdin pipe, the write end of the stdout pipe and `NUL` (stderr: the host
//!   writes nothing there in this mode, and a discarded stream can never fill up and stall it). The
//!   tray's ends are not inheritable. One creation at a time (`winproc::SPAWN`).
//! - **Its own job**: an anonymous job (`KILL_ON_JOB_CLOSE`) per request, holding this child (and
//!   whatever it would start) only: never an MCP server's job, so ending it ends nothing else.
//!   Assigned at creation (`PROC_THREAD_ATTRIBUTE_JOB_LIST`); if the tray dies, Windows ends it.
//! - **Created suspended**: the request is "sent" only when `ResumeThread` succeeds, and that call
//!   is made only by `CancelToken::commit_start`, under the mutex the quit's cancel takes (Round 1,
//!   S2C5-R1-01): a cancel linearized first ends the child unrun (`NotStarted(Cancelled)`), a
//!   deadline already passed too (`NotStarted(TimedOut)`, S2C5-R1-04).
//! - **The same application directory**: the child's environment is the tray's with
//!   `MEMOCAMPUS_APP_DIR` set to the tray's own application directory and `MEMOCAMPUS_DB` removed;
//!   the vault is only ever the one the request names.
//!
//! I/O: two helper threads for the one request, one writing the request and closing stdin, one
//! reading stdout up to one byte beyond the limit, so neither direction can block the other. The
//! operations thread waits on the process with one deadline counted from the start
//! (`ADMIN_TIMEOUT`), checking the quit's `CancelToken` every `POLL`; at the deadline, at a cancel
//! or at an oversized answer the whole job is ended.
//!
//! # Time
//!
//! - `ADMIN_TIMEOUT` (20 s) is the request's own deadline: from `run`'s start to the answer. It is
//!   checked at the start's commit and in the wait; it is not a bound on everything `run` does.
//! - Clean-up (Round 1, S2C5-R1-05) after the job is ended has one budget, `REAP_WAIT` (2 s), for
//!   the process's end and both helpers together, never reset between them.
//! - Beyond those: up to one `POLL` (25 ms) before a cancel or the deadline is seen, the scheduler,
//!   and the synchronous calls before the deadline is first looked at (`winproc::SPAWN`, which a
//!   server's start may hold for its own `CreateProcessW`, and this request's `CreateProcessW`).
//! - The quit does not wait for any of it beyond its own bounds: the session's end has 2.5 s
//!   (`SESSION_END_WAIT`), within which a cancelled request ends in about `POLL` plus its clean-up.
//!
//! # Helpers that do not end in time
//!
//! Each helper owns one pipe end (the writer the stdin write end, the reader the stdout read end)
//! and a channel sender, nothing else. Its I/O ends when the other end of its pipe is closed: the
//! child's ends are held only by processes of the request's job (the job allows no breakaway, and
//! the tray's own copies of those ends are closed right after the creation), and those are ended by
//! `TerminateJobObject`, or, should that fail, when the job's last handle closes as `run` returns
//! (`KILL_ON_JOB_CLOSE`). Pending I/O is also cancelled (`CancelSynchronousIo`) again and again
//! within the budget. A helper still running when the budget is spent is detached: it ends as soon
//! as its pipe does, by the same reasons, or with the tray's process. Only a process outside the job
//! holding a copy of a child's pipe end (which only code of the same user that duplicates handles
//! into other processes could arrange) would keep one alive longer; nothing of the tray does.

use crate::admin::{
    classify, AdminOutcome, AdminRequest, AdminRunner, CancelToken, Exchange, NotStarted,
    StartCommit, ADMIN_FLAG, ADMIN_TIMEOUT, MAX_RESPONSE_BYTES, NATIVE_HOST_EXE,
};
use crate::cmdline::command_line;
use crate::winproc::{environment_block, inheritable, job, owned, pipe, wide, SPAWN};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, HANDLE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::JobObjects::TerminateJobObject;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
    EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};
use windows_sys::Win32::System::IO::CancelSynchronousIo;

/// How often the wait looks at the quit's cancel and at the reader.
const POLL: Duration = Duration::from_millis(25);
/// After the job is ended: one budget for its process's end and both helper threads together
/// (their I/O cancelled again and again meanwhile).
const REAP_WAIT: Duration = Duration::from_secs(2);

/// The Native Host beside `tray_exe` (the installer puts both in one directory). Only an absolute
/// path: never a name for a search.
pub fn exe_beside(tray_exe: &Path) -> Option<PathBuf> {
    let dir = tray_exe.parent()?;
    dir.is_absolute().then(|| dir.join(NATIVE_HOST_EXE))
}

/// The environment changes for the host: the tray's application directory, and no development
/// database override.
pub fn admin_environment(app_dir: &Path) -> Vec<(OsString, Option<OsString>)> {
    vec![
        (
            "MEMOCAMPUS_APP_DIR".into(),
            Some(app_dir.as_os_str().into()),
        ),
        ("MEMOCAMPUS_DB".into(), None),
    ]
}

/// The production runner.
pub struct ProcessAdmin {
    pub exe: PathBuf,
    pub app_dir: PathBuf,
    pub cancel: CancelToken,
    pub timeout: Duration,
    /// Appended after `--mcp-admin`. Production leaves this empty (the host refuses any other
    /// argument); the tests use it to select what a stand-in host does.
    pub extra_args: Vec<OsString>,
    /// Tests only (production leaves it `None`): called on the operations thread when the suspended
    /// host and its helpers exist, just before the start is committed, outside every lock, so a
    /// test can put a cancel before or after that point deterministically.
    pub before_commit: Option<Box<dyn FnMut() + Send>>,
}

impl ProcessAdmin {
    pub fn new(exe: PathBuf, app_dir: PathBuf, cancel: CancelToken) -> Self {
        Self {
            exe,
            app_dir,
            cancel,
            timeout: ADMIN_TIMEOUT,
            extra_args: Vec::new(),
            before_commit: None,
        }
    }
}

impl AdminRunner for ProcessAdmin {
    fn run(&mut self, request: &AdminRequest) -> AdminOutcome {
        let deadline = Instant::now() + self.timeout;
        let bytes = match request.encode() {
            Ok(bytes) => bytes,
            Err(error) => return AdminOutcome::NotStarted(NotStarted::Request(error)),
        };
        let exchange = exchange(self, &bytes, deadline);
        classify(request, exchange)
    }

    fn read_token(&mut self, request: &AdminRequest) -> crate::connect::TokenOutcome {
        let deadline = Instant::now() + self.timeout;
        let Ok(bytes) = request.encode_as("read_token") else {
            return crate::connect::TokenOutcome::Expired;
        };
        crate::connect::classify(request, exchange(self, &bytes, deadline))
    }

    fn regenerate_token(
        &mut self,
        request: &AdminRequest,
        generation: &str,
    ) -> crate::connect::RegenerationOutcome {
        let deadline = Instant::now() + self.timeout;
        if !crate::settings::is_instance_id(generation) {
            return crate::connect::RegenerationOutcome::Rejected;
        }
        let Ok(bytes) = request.encode_with_generation("regenerate_token", Some(generation)) else {
            return crate::connect::RegenerationOutcome::Rejected;
        };
        crate::connect::classify_regeneration(request, exchange(self, &bytes, deadline))
    }
}

/// The child, until it is reaped. Field order is drop order: the thread and process handles, then
/// the job (closing its last handle ends whatever is still in it).
struct Child {
    thread: Option<OwnedHandle>,
    process: OwnedHandle,
    job: OwnedHandle,
}

impl Child {
    fn end_job(&self) {
        // SAFETY: the job this request created and owns; ends every process in it, nothing else.
        unsafe { TerminateJobObject(self.job.as_raw_handle() as HANDLE, 1) };
    }

    /// The exit code, once the process has ended (waiting at most `wait`).
    fn exited(&self, wait: Duration) -> Option<i32> {
        let handle = self.process.as_raw_handle() as HANDLE;
        // SAFETY: a valid process handle owned by `self`.
        if unsafe { WaitForSingleObject(handle, wait.as_millis() as u32) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: as above; `code` is live for the call.
        (unsafe { GetExitCodeProcess(handle, &mut code) } != 0).then_some(code as i32)
    }
}

/// What the reader saw.
enum Output {
    Done(OutputBytes),
    Overflow,
    Failed,
}

/// Covers the reader's buffer even when a timeout drops a reply without classifying it.
#[derive(Default)]
struct OutputBytes(Vec<u8>);

impl Drop for OutputBytes {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

/// The tray's ends of the child's stdin and stdout, and the child.
struct Started {
    child: Child,
    stdin: OwnedHandle,
    stdout: OwnedHandle,
}

fn spawn(admin: &ProcessAdmin) -> Result<Started, NotStarted> {
    if !admin.exe.is_absolute() || !admin.exe.is_file() {
        return Err(NotStarted::ExeMissing);
    }
    let _one_at_a_time = SPAWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let failed = |_: io::Error| NotStarted::LaunchFailed;
    let job = job().map_err(failed)?;
    let (stdin_read, stdin_write) = pipe(true).map_err(failed)?;
    let (stdout_read, stdout_write) = pipe(false).map_err(failed)?;
    let nul_name = wide(OsStr::new("NUL"));
    let attributes = inheritable();
    // SAFETY: a NUL-terminated name and a live attribute block.
    let nul = owned(unsafe {
        CreateFileW(
            nul_name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes,
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    })
    .map_err(failed)?;
    let inherited: [HANDLE; 3] = [
        stdin_read.as_raw_handle() as HANDLE,
        stdout_write.as_raw_handle() as HANDLE,
        nul.as_raw_handle() as HANDLE,
    ];
    let job_list: [HANDLE; 1] = [job.as_raw_handle() as HANDLE];

    let mut args: Vec<OsString> = vec![ADMIN_FLAG.into()];
    args.extend(admin.extra_args.iter().cloned());
    let mut line = command_line(admin.exe.as_os_str(), &args);
    let application = wide(admin.exe.as_os_str());
    let environment = environment_block(
        std::env::vars_os().collect(),
        &admin_environment(&admin.app_dir),
    );
    // The host's own directory: never the tray's current directory.
    let directory = admin.exe.parent().map(|dir| wide(dir.as_os_str()));

    let mut size = 0usize;
    // SAFETY: the documented size query: a null list and a live out-size.
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut size) };
    let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let list = storage.as_mut_ptr().cast();
    // SAFETY: `list` has `size` bytes, as the query above asked.
    if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) } == 0 {
        return Err(NotStarted::LaunchFailed);
    }
    struct ListGuard(*mut std::ffi::c_void);
    impl Drop for ListGuard {
        fn drop(&mut self) {
            // SAFETY: an initialised list that is deleted once.
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _guard = ListGuard(list);
    // SAFETY: the value arrays outlive `CreateProcessW` below; sizes are their byte lengths.
    let attributes_set = unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            inherited.as_ptr().cast(),
            std::mem::size_of_val(&inherited),
            std::ptr::null_mut(),
            std::ptr::null(),
        ) != 0
            && UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                job_list.as_ptr().cast(),
                std::mem::size_of_val(&job_list),
                std::ptr::null_mut(),
                std::ptr::null(),
            ) != 0
    };
    if !attributes_set {
        return Err(NotStarted::LaunchFailed);
    }
    // SAFETY: plain-data structs, zeroed, then the fields that matter set.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin_read.as_raw_handle() as HANDLE;
    startup.StartupInfo.hStdOutput = stdout_write.as_raw_handle() as HANDLE;
    startup.StartupInfo.hStdError = nul.as_raw_handle() as HANDLE;
    startup.lpAttributeList = list;
    // SAFETY: as above.
    let mut created: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let flags = EXTENDED_STARTUPINFO_PRESENT
        | DETACHED_PROCESS
        | CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT;
    // SAFETY: every pointer is to live, NUL-terminated or sized data; `line` is writable as
    // `CreateProcessW` requires; the handle list names handles that are open and inheritable.
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            flags,
            environment.as_ptr().cast(),
            directory
                .as_ref()
                .map_or(std::ptr::null(), |dir| dir.as_ptr()),
            &startup.StartupInfo,
            &mut created,
        )
    };
    if ok == 0 {
        // SAFETY: straight after the call.
        let error = unsafe { GetLastError() };
        return Err(
            if error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND {
                NotStarted::ExeMissing
            } else {
                NotStarted::LaunchFailed
            },
        );
    }
    let process = owned(created.hProcess).map_err(failed)?;
    let Ok(thread) = owned(created.hThread) else {
        // Never resumed, so never run.
        // SAFETY: the process handle created and owned just above.
        unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, 1) };
        return Err(NotStarted::LaunchFailed);
    };
    // The child holds its ends now; ours of them close, so each pipe ends when the child's does.
    drop(stdin_read);
    drop(stdout_write);
    drop(nul);
    Ok(Started {
        child: Child {
            thread: Some(thread),
            process,
            job,
        },
        stdin: stdin_write,
        stdout: stdout_read,
    })
}

/// One run of the host for `request` (its bytes): what was seen of it, within `deadline`.
fn exchange(admin: &mut ProcessAdmin, request: &[u8], deadline: Instant) -> Exchange {
    if admin.cancel.is_cancelled() {
        return Exchange::NotStarted(NotStarted::Cancelled);
    }
    let Started {
        mut child,
        stdin,
        stdout,
    } = match spawn(admin) {
        Ok(started) => started,
        Err(reason) => return Exchange::NotStarted(reason),
    };
    // The helpers first, while the child cannot run yet: if they cannot be started, it never runs.
    let (written_tx, written) = mpsc::channel::<io::Result<()>>();
    let (read_tx, read) = mpsc::channel::<Output>();
    let bytes = request.to_vec();
    let writer = std::thread::Builder::new()
        .name("admin-stdin".into())
        .spawn(move || {
            let mut pipe = File::from(stdin);
            let result = pipe.write_all(&bytes).and_then(|()| pipe.flush());
            drop(pipe); // the end of the request
            let _ = written_tx.send(result);
        });
    let reader = std::thread::Builder::new()
        .name("admin-stdout".into())
        .spawn(move || {
            let _ = read_tx.send(read_bounded(File::from(stdout)));
        });
    let (writer, reader) = match (writer, reader) {
        (Ok(writer), Ok(reader)) => (writer, reader),
        (writer, reader) => {
            child.end_job();
            reap(&child, [writer.ok(), reader.ok()]);
            return Exchange::NotStarted(NotStarted::LaunchFailed);
        }
    };
    if let Some(hook) = admin.before_commit.as_mut() {
        hook();
    }
    // The start's commit: the cancel, the deadline and `ResumeThread` under the cancel's mutex.
    let thread = child.thread.take().expect("a suspended child");
    let commit = admin.cancel.commit_start(deadline, || {
        // SAFETY: the primary thread handle of the suspended child, owned here.
        unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) != u32::MAX }
    });
    drop(thread);
    let unrun = match commit {
        StartCommit::Started => None,
        StartCommit::Cancelled => Some(NotStarted::Cancelled),
        StartCommit::TimedOut => Some(NotStarted::TimedOut),
        StartCommit::Failed => Some(NotStarted::LaunchFailed),
    };
    if let Some(reason) = unrun {
        // Never resumed: it ran nothing, and is ended with its job.
        child.end_job();
        reap(&child, [Some(writer), Some(reader)]);
        return Exchange::NotStarted(reason);
    }
    // Sent. From here on the result is never `NotStarted`.
    let mut output: Option<OutputBytes> = None;
    let mut exit_code: Option<i32> = None;
    let mut arrived: Option<Output> = None;
    let seen = loop {
        if admin.cancel.is_cancelled() {
            break Exchange::Cancelled;
        }
        if output.is_none() {
            let next = match arrived.take() {
                Some(next) => Ok(next),
                None => read.try_recv(),
            };
            match next {
                Ok(Output::Done(bytes)) => output = Some(bytes),
                Ok(Output::Overflow) => break Exchange::Overflow,
                Ok(Output::Failed) | Err(mpsc::TryRecvError::Disconnected) => break Exchange::Io,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if exit_code.is_none() {
            exit_code = child.exited(Duration::ZERO);
        }
        if let (Some(_), Some(code)) = (&output, exit_code) {
            break Exchange::Finished {
                stdout: std::mem::take(&mut output.take().unwrap_or_default().0),
                exit_code: code,
            };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break Exchange::TimedOut;
        }
        // Wait for what is still missing, a short slice at most (to look at the cancel again):
        // the process's end, else the reader's.
        let slice = left.min(POLL);
        if exit_code.is_none() {
            exit_code = child.exited(slice);
        } else {
            match read.recv_timeout(slice) {
                Ok(next) => arrived = Some(next),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Exchange::Io,
            }
        }
    };
    // Whatever was seen, nothing of the job is left running (a child it started included).
    child.end_job();
    reap(&child, [Some(writer), Some(reader)]);
    let _ = written.try_recv(); // a write that failed (the host ended first) decides nothing
    seen
}

/// Reads `stdout` to its end, at most one byte beyond `MAX_RESPONSE_BYTES`.
fn read_bounded(stdout: File) -> Output {
    let mut bytes = OutputBytes::default();
    match stdout
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes.0)
    {
        Ok(_) if bytes.0.len() > MAX_RESPONSE_BYTES => Output::Overflow,
        Ok(_) => Output::Done(bytes),
        Err(_) => Output::Failed,
    }
}

/// After the job was ended: its process waited for, and both helpers joined, all within one budget
/// (`REAP_WAIT`, Round 1, S2C5-R1-05).
fn reap(child: &Child, helpers: [Option<JoinHandle<()>>; 2]) {
    reap_until(
        Instant::now() + REAP_WAIT,
        |left| {
            let _ = child.exited(left);
        },
        helpers,
    );
}

/// The clean-up within `until`: `wait_process` is given what is left of it, the helpers what is left
/// after that (never a new budget). Pending pipe I/O of a helper still running is cancelled again
/// and again (`CancelSynchronousIo`), every 5 ms. A helper still running at `until` is detached (see
/// the module's documentation). Returns how many were detached.
fn reap_until(
    until: Instant,
    wait_process: impl FnOnce(Duration),
    helpers: [Option<JoinHandle<()>>; 2],
) -> usize {
    wait_process(until.saturating_duration_since(Instant::now()));
    let mut detached = 0;
    for helper in helpers.into_iter().flatten() {
        while !helper.is_finished() && Instant::now() < until {
            // SAFETY: the handle of a thread this function owns, still running (its JoinHandle
            // is held); cancels only that thread's synchronous I/O.
            unsafe { CancelSynchronousIo(helper.as_raw_handle() as HANDLE) };
            std::thread::sleep(Duration::from_millis(5));
        }
        if helper.is_finished() {
            let _ = helper.join();
        } else {
            detached += 1;
        }
    }
    detached
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clean_up_has_one_budget_for_the_process_and_both_helpers() {
        // A process that takes the whole budget and two helpers that never end (blocked on a
        // channel, which no I/O cancel reaches): the clean-up still ends at its one deadline.
        let (hold, wait) = mpsc::channel::<()>();
        let wait = std::sync::Arc::new(std::sync::Mutex::new(wait));
        let helper = || {
            let wait = std::sync::Arc::clone(&wait);
            std::thread::spawn(move || {
                let _ = wait.lock().unwrap().recv();
            })
        };
        let (first, second) = (helper(), helper());
        let budget = Duration::from_millis(600);
        let started = Instant::now();
        let mut given = Duration::ZERO;
        let detached = reap_until(
            started + budget,
            |left| {
                given = left;
                std::thread::sleep(left);
            },
            [Some(first), Some(second)],
        );
        let took = started.elapsed();
        assert!(given <= budget);
        assert_eq!(detached, 2);
        assert!(took >= budget, "{took:?}");
        assert!(
            took < budget + Duration::from_millis(400),
            "one budget, not one per stage: {took:?}"
        );
        drop(hold); // the detached helpers end with their channel
    }

    #[test]
    fn the_host_is_the_one_beside_the_tray_by_its_full_path_only() {
        assert_eq!(
            exe_beside(Path::new(
                r"C:\Program Files\Memocampus\memocampus-tray.exe"
            )),
            Some(PathBuf::from(
                r"C:\Program Files\Memocampus\memocampus-native-host.exe"
            ))
        );
        // A bare name has no directory to be beside: no search, no current directory.
        assert_eq!(exe_beside(Path::new("memocampus-tray.exe")), None);
        assert_eq!(exe_beside(Path::new(r"tray\memocampus-tray.exe")), None);
    }

    #[test]
    fn the_host_sees_the_trays_application_directory_and_no_database_override() {
        let vars: Vec<(OsString, OsString)> = vec![
            ("Path".into(), r"C:\Windows".into()),
            ("memocampus_db".into(), r"C:\elsewhere\db.sqlite3".into()),
            ("MEMOCAMPUS_APP_DIR".into(), r"C:\someone-else".into()),
            ("LOCALAPPDATA".into(), r"C:\Users\u\AppData\Local".into()),
        ];
        let block = environment_block(vars, &admin_environment(Path::new(r"C:\tray\app")));
        let text = String::from_utf16(&block).unwrap();
        let entries: Vec<&str> = text.split('\0').filter(|e| !e.is_empty()).collect();
        assert!(
            entries.contains(&r"MEMOCAMPUS_APP_DIR=C:\tray\app"),
            "{entries:?}"
        );
        assert!(!entries
            .iter()
            .any(|e| e.to_lowercase().starts_with("memocampus_db=")));
        assert!(!entries.iter().any(|e| e.contains("someone-else")));
        assert!(entries.contains(&"Path=C:\\Windows"));
    }
}
