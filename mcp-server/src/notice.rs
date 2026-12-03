//! The generation notice (Issue #105, Slice 2C-6B): how a supervisor that started this process (the
//! Windows tray) learns which approval generation this process pinned at its start.
//!
//! It is an anonymous pipe whose write end this process inherited; the supervisor holds the only
//! read end and made it for this process alone. It exists only when `--generation-notice-handle
//! <n>` is given (HTTP transport only); without it nothing here runs.
//!
//! The notice is said once, after the start was admitted and the token issued under that very
//! approval (`main.rs`, steps 1 to 3), and before the port is bound: exactly `NOTICE_LEN` bytes,
//! `MCGEN/1 <generation>\n` (the tag and its version, one space, the generation in its canonical
//! form, a line feed), and then the end is closed, so the supervisor sees one whole notice and the
//! end of the pipe. The generation is the one the store refuses every other generation by (F-03):
//! it is taken from the start's admission, never read again from the approvals, so a re-approval
//! after the start never shows here. A start that is refused says nothing.
//!
//! It is a statement for a display, never a permission: a notice that cannot be given leaves every
//! check of this process as it is (the supervisor then reports the generation unverified). No token,
//! key, path or content of a vault is in it, and the handle value is never logged.

use memocampus_native_host::mcp_publication::Generation;

/// The command-line flag that carries the inherited write end.
pub const FLAG: &str = "--generation-notice-handle";
/// The tag and its version, then one space.
pub const TAG: &[u8] = b"MCGEN/1 ";
/// The whole notice: the tag, a canonical UUID (36 bytes) and a line feed.
pub const NOTICE_LEN: usize = TAG.len() + 36 + 1;

/// The notice of `generation` (always canonical: `Generation` holds nothing else).
pub fn encode(generation: &Generation) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(NOTICE_LEN);
    bytes.extend_from_slice(TAG);
    bytes.extend_from_slice(generation.as_str().as_bytes());
    bytes.push(b'\n');
    debug_assert_eq!(bytes.len(), NOTICE_LEN);
    bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// Not a pipe, or one of this process's standard handles: nothing is written to it.
    NotAPipe,
    /// The write failed or was short (the supervisor gave up, or is gone).
    Write,
    /// Notice channels exist on Windows only.
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

impl SendError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotAPipe => "notice_not_a_pipe",
            Self::Write => "notice_write_failed",
            Self::Unsupported => "notice_unsupported",
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::SendError;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, WriteFile, FILE_TYPE_PIPE};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    /// Writes `bytes` whole to the inherited pipe `value` and closes it. A value that is not a pipe
    /// of this process (or is a standard handle) is neither written to nor closed.
    pub fn send(value: usize, bytes: &[u8]) -> Result<(), SendError> {
        let handle = value as HANDLE;
        // SAFETY: these calls only query a handle value; an invalid value makes them fail.
        unsafe {
            for standard in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                if GetStdHandle(standard) == handle {
                    return Err(SendError::NotAPipe);
                }
            }
            if GetFileType(handle) != FILE_TYPE_PIPE {
                return Err(SendError::NotAPipe);
            }
        }
        let mut written = 0u32;
        // SAFETY: `bytes` is live and at most a few dozen bytes; `written` is live; the handle is a
        // pipe of this process (checked above). An anonymous pipe takes this at once.
        let ok = unsafe {
            WriteFile(
                handle,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the inherited handle, closed once: the end of the notice.
        unsafe { CloseHandle(handle) };
        if ok == 0 || written as usize != bytes.len() {
            return Err(SendError::Write);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::SendError;

    pub fn send(_: usize, _: &[u8]) -> Result<(), SendError> {
        Err(SendError::Unsupported)
    }
}

pub use imp::send;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_is_the_tag_the_canonical_generation_and_a_line_feed() {
        let generation = Generation::parse("7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap();
        let bytes = encode(&generation);
        assert_eq!(NOTICE_LEN, 45);
        assert_eq!(bytes, b"MCGEN/1 7c9e6679-7425-40de-944b-e07fc1f90ae7\n");
        // The tray's reader takes exactly this (the two sides are kept apart, so checked here).
        assert_eq!(
            memocampus_tray::notice::parse(&bytes).as_deref(),
            Some(generation.as_str())
        );
        assert_eq!(memocampus_tray::notice::NOTICE_LEN, NOTICE_LEN);
        assert_eq!(memocampus_tray::notice::TAG, TAG);
        assert_eq!(memocampus_tray::notice::FLAG, FLAG);
    }

    #[cfg(windows)]
    #[test]
    fn a_standard_handle_or_garbage_is_not_written_to() {
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
        let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) } as usize;
        if stderr != 0 {
            assert_eq!(send(stderr, b"x"), Err(SendError::NotAPipe));
        }
        assert_eq!(send(0x7fff_fff0, b"x"), Err(SendError::NotAPipe));
    }
}
