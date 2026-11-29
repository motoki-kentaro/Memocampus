//! The bearer token of the Streamable HTTP transport.
//!
//! Issue #105, Slice 2A: one token per MCP instance, in `<app dir>\mcp\instances\<instance id>\
//! http-token` (the app directory of the policy: `%LOCALAPPDATA%\Memocampus`, or
//! `MEMOCAMPUS_APP_DIR`; `mcp_publication::InstanceId::token_path`), so a client holding one
//! instance's token is refused by every other. The token of earlier versions (`<app dir>\
//! mcp-http-token`, one per Windows user) is never read. The file inherits the ACL of the app
//! directory, which on a standard profile grants access to the user, SYSTEM and Administrators only.
//! It is created on the first HTTP start of an approved instance from 32 bytes of the operating
//! system's CSPRNG (`getrandom`), written as 64 lowercase hex digits, and never rewritten: a
//! restart reads the same token. A file that is not exactly one such token refuses the start; it is
//! never repaired.
//!
//! Round 1, F-02: it is read or made only while the starting server holds the approvals lock
//! shared and has confirmed, under it, the very approval it admitted its vault under
//! (`load_or_create` takes the `ReadHold` as proof). No writer of the approvals (which removes
//! tokens under the same lock, exclusively) can run meanwhile, so a token is never made after its
//! approval was revoked, moved to another vault or its instance deleted.
//!
//! Round 1, F-06: several servers of one instance may hold the lock shared together and start at
//! once. The token is written whole to `http-token.<random>.tmp` in the instance's directory, then
//! put in place by a rename that never replaces (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`).
//! Exactly one rename wins; every other start removes its own temporary file and reads the winner's,
//! so all agree on one complete token, and no start ever sees a partly written one. A crash leaves
//! at most a temporary file (never `http-token`), which a writer of the approvals removes with the
//! token.
//!
//! Revocation: the running server compares every request's token with the file as well as with the
//! token it started with (`Token::is_current`). Deleting the file (a new token for the instance, the
//! instance deleted, or its approval moved to another vault: `mcp_publication::record` removes it)
//! refuses the old token at once, even in a server nobody can stop; the next start makes a new one.
//! This is the credential only: what a request may read is the approval's business, checked at every
//! read.
//!
//! The token never appears in a log, on stdout or stderr, or in a URL; it is accepted only in an
//! `Authorization: Bearer` header and compared in constant time.

use memocampus_native_host::mcp_publication::{ReadHold, TOKEN_TEMP_PREFIX, TOKEN_TEMP_SUFFIX};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const TOKEN_BYTES: usize = 32;
pub const TOKEN_CHARS: usize = TOKEN_BYTES * 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    /// The random generator failed.
    Random,
    /// The file could not be created or read.
    Io,
    /// The file exists but does not hold one token.
    Invalid,
}

impl TokenError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Random => "token_random_failed",
            Self::Io => "token_io_failed",
            Self::Invalid => "token_file_invalid",
        }
    }
}

/// A loaded token, and the file it came from. `Debug` does not show it.
pub struct Token {
    value: [u8; TOKEN_CHARS],
    file: Option<PathBuf>,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

/// A token file is 64 characters and at most a line break; anything much larger is not one.
const MAX_FILE_BYTES: u64 = 128;

fn read_file(file: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn is_token(text: &[u8]) -> bool {
    text.len() == TOKEN_CHARS
        && text
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

impl Token {
    fn parse(text: &[u8]) -> Result<Self, TokenError> {
        // A trailing line break (an editor, `Set-Content`) is tolerated; nothing else is.
        let text = text
            .strip_suffix(b"\r\n")
            .or_else(|| text.strip_suffix(b"\n"))
            .unwrap_or(text);
        if !is_token(text) {
            return Err(TokenError::Invalid);
        }
        let mut token = [0u8; TOKEN_CHARS];
        token.copy_from_slice(text);
        Ok(Self {
            value: token,
            file: None,
        })
    }

    fn generate() -> Result<Self, TokenError> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| TokenError::Random)?;
        let mut token = [0u8; TOKEN_CHARS];
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for (i, byte) in bytes.iter().enumerate() {
            token[2 * i] = HEX[usize::from(byte >> 4)];
            token[2 * i + 1] = HEX[usize::from(byte & 0x0f)];
        }
        Ok(Self {
            value: token,
            file: None,
        })
    }

    fn from_file(file: &Path, text: &[u8]) -> Result<Self, TokenError> {
        Self::parse(text).map(|token| Self {
            file: Some(file.to_path_buf()),
            ..token
        })
    }

    /// Whether `presented` is this token. The time taken depends only on the length of
    /// `presented`, never on where it first differs.
    pub fn matches(&self, presented: &[u8]) -> bool {
        let mut difference = u8::from(presented.len() != TOKEN_CHARS);
        for (i, expected) in self.value.iter().enumerate() {
            let byte = presented.get(i).copied().unwrap_or(0);
            difference |= expected ^ byte;
        }
        std::hint::black_box(difference) == 0
    }

    /// Whether the token file still holds this very token (it was not deleted or replaced since
    /// the server started). Anything that cannot be read as this token is "no longer".
    pub fn is_current(&self) -> bool {
        let Some(file) = &self.file else {
            return true;
        };
        read_file(file)
            .ok()
            .and_then(|text| Self::parse(&text).ok())
            .is_some_and(|now| self.matches(&now.value))
    }
}

/// Puts `temp` at `file` unless `file` exists: atomic, never replacing (`AlreadyExists` then).
#[cfg(windows)]
fn place_new(temp: &Path, file: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both are valid NUL-terminated UTF-16 strings that outlive the call. Without
    // MOVEFILE_REPLACE_EXISTING an existing `file` fails the call (ERROR_ALREADY_EXISTS).
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn place_new(temp: &Path, file: &Path) -> std::io::Result<()> {
    fs::hard_link(temp, file)?;
    let _ = fs::remove_file(temp);
    Ok(())
}

/// The token in `file` (an instance's `http-token`), created there, with the instance's directory,
/// if there is none. `created` tells whether this call made it. `_hold`: the approvals lock, held
/// by the caller after it confirmed its approval under it (F-02).
pub fn load_or_create(_hold: &ReadHold, file: &Path) -> Result<(Token, bool), TokenError> {
    match read_file(file) {
        Ok(text) => return Token::from_file(file, &text).map(|token| (token, false)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(TokenError::Io),
    }
    let token = Token::generate()?;
    let dir = file.parent().ok_or(TokenError::Io)?;
    fs::create_dir_all(dir).map_err(|_| TokenError::Io)?;
    let suffix = getrandom::u64().map_err(|_| TokenError::Random)?;
    let temp = dir.join(format!(
        "{TOKEN_TEMP_PREFIX}{suffix:016x}{TOKEN_TEMP_SUFFIX}"
    ));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut out| {
            out.write_all(&token.value)?;
            out.sync_all()
        });
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(TokenError::Io);
    }
    match place_new(&temp, file) {
        Ok(()) => Ok((
            Token {
                file: Some(file.to_path_buf()),
                ..token
            },
            true,
        )),
        // Another start of the instance put its own first: that one, complete, for both.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&temp);
            let text = read_file(file).map_err(|_| TokenError::Io)?;
            Token::from_file(file, &text).map(|token| (token, false))
        }
        Err(_) => {
            let _ = fs::remove_file(&temp);
            Err(TokenError::Io)
        }
    }
}

/// The token of an `Authorization` header value: `Bearer <token>`, the scheme in any case.
pub fn bearer(header: &[u8]) -> Option<&[u8]> {
    let (scheme, rest) = header.split_at_checked(7)?;
    (scheme.eq_ignore_ascii_case(b"bearer ")).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("memocampus-token-{}", getrandom::u64().unwrap()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// The approvals lock of `dir`, held shared as a starting server holds it.
    fn hold(dir: &Path) -> ReadHold {
        fs::create_dir_all(dir).unwrap();
        ReadHold::acquire(dir).unwrap()
    }

    /// What is in the instance's directory besides its token.
    fn others(file: &Path) -> Vec<String> {
        fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "http-token")
            .collect()
    }

    /// The token file of an instance in a fresh directory.
    fn file_in(dir: &Path) -> PathBuf {
        dir.join("mcp")
            .join("instances")
            .join("0f8fad5b-d9cb-469f-a165-70867728950e")
            .join("http-token")
    }

    #[test]
    fn a_token_is_created_once_and_read_back_unchanged() {
        let dir = temp();
        let file = file_in(&dir);
        let (first, created) = load_or_create(&hold(&dir), &file).unwrap();
        assert!(created);
        let text = fs::read(&file).unwrap();
        assert!(is_token(&text), "{:?}", String::from_utf8_lossy(&text));
        let (second, created) = load_or_create(&hold(&dir), &file).unwrap();
        assert!(!created);
        assert!(second.matches(&first.value));
        let elsewhere = temp();
        let (other, _) = load_or_create(&hold(&elsewhere), &file_in(&elsewhere)).unwrap();
        assert!(!other.matches(&first.value), "two files, two tokens");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_first_starts_of_one_instance_agree_on_one_token() {
        // F-06: every start holds the lock shared, so the lock does not order them; the rename that
        // never replaces does. All released at once by a barrier, many times over.
        for _ in 0..20 {
            let dir = temp();
            let file = file_in(&dir);
            fs::create_dir_all(&dir).unwrap();
            let barrier = std::sync::Barrier::new(8);
            let results: Vec<(Token, bool)> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            let held = ReadHold::acquire(&dir).unwrap();
                            barrier.wait();
                            load_or_create(&held, &file).unwrap()
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let text = fs::read(&file).unwrap();
            assert!(is_token(&text), "complete, never torn");
            for (token, _) in &results {
                assert!(token.matches(&text), "one token for all");
            }
            assert_eq!(
                results.iter().filter(|(_, created)| *created).count(),
                1,
                "exactly one start made it"
            );
            assert!(others(&file).is_empty(), "no temporary file is left");
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_start_that_crashed_while_writing_leaves_no_token_and_the_next_makes_one() {
        let dir = temp();
        let file = file_in(&dir);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        // What a crash between the write and the rename leaves: a temporary file only.
        let left = file
            .parent()
            .unwrap()
            .join("http-token.00000000deadbeef.tmp");
        fs::write(&left, "0123456789abcdef".repeat(2)).unwrap();
        assert!(!file.exists());
        let (token, created) = load_or_create(&hold(&dir), &file).unwrap();
        assert!(created && token.is_current());
        assert!(!token.matches(&fs::read(&left).unwrap()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_deleted_or_replaced_token_file_revokes_the_running_token() {
        let dir = temp();
        let file = file_in(&dir);
        let (token, _) = load_or_create(&hold(&dir), &file).unwrap();
        assert!(token.is_current());
        let saved = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert!(!token.is_current(), "deleted");
        let (new, created) = load_or_create(&hold(&dir), &file).unwrap();
        assert!(created && !new.matches(&saved));
        assert!(!token.is_current(), "replaced by another");
        assert!(new.is_current());
        fs::write(&file, "not a token").unwrap();
        assert!(!new.is_current(), "damaged");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_is_not_exactly_one_token_refuses_the_start() {
        let dir = temp();
        let file = file_in(&dir);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let good = "0123456789abcdef".repeat(4);
        for bad in [
            String::new(),
            good[..63].to_owned(),
            format!("{good}0"),
            good.to_uppercase(),
            format!(" {good}"),
            format!("{good}\n\n"),
            "g".repeat(64),
        ] {
            fs::write(&file, &bad).unwrap();
            assert_eq!(
                load_or_create(&hold(&dir), &file).unwrap_err(),
                TokenError::Invalid,
                "{bad:?}"
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), bad, "never rewritten");
            assert!(others(&file).is_empty(), "nothing written beside it");
        }
        for ok in [good.clone(), format!("{good}\n"), format!("{good}\r\n")] {
            fs::write(&file, &ok).unwrap();
            let (token, created) = load_or_create(&hold(&dir), &file).unwrap();
            assert!(!created && token.matches(good.as_bytes()));
        }
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn only_the_exact_token_matches() {
        let token = Token::parse("0123456789abcdef".repeat(4).as_bytes()).unwrap();
        let good = "0123456789abcdef".repeat(4);
        assert!(token.matches(good.as_bytes()));
        for bad in [
            "",
            &good[..63],
            &format!("{good}0"),
            &good.to_uppercase(),
            &format!("{}1", &good[..63]),
        ] {
            assert!(!token.matches(bad.as_bytes()), "{bad:?}");
        }
        assert_eq!(format!("{token:?}"), "Token(..)");
    }

    #[test]
    fn the_bearer_scheme_is_case_insensitive_and_required() {
        assert_eq!(bearer(b"Bearer abc"), Some(&b"abc"[..]));
        assert_eq!(bearer(b"bearer abc"), Some(&b"abc"[..]));
        assert_eq!(bearer(b"BEARER abc"), Some(&b"abc"[..]));
        for bad in [
            &b"Basic abc"[..],
            b"Bearer",
            b"Bearerabc",
            b"",
            b"Token abc",
        ] {
            assert_eq!(bearer(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
    }
}
