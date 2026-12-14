//! The generation notice (Issue #105, Slice 2C-6B): what a server this tray started says, once, of
//! the approval generation it pinned at its start (`memocampus-mcp`'s `notice.rs` writes it).
//!
//! The channel is an anonymous pipe made for one child only (`winproc`): the child inherits the
//! write end and nothing else of it; the tray keeps the read end, which no other process holds. So
//! what is read on it is that child's, and the start it belongs to is the one whose child it is
//! (`LaunchId`): nothing on the pipe names a start, a process id or anything else.
//!
//! The notice is exactly `NOTICE_LEN` bytes, `MCGEN/1 <generation>\n`: a fixed tag with its
//! version, one space, the generation in its canonical form (a version 4 UUID, lower case,
//! hyphenated: what the Native Host draws at every grant) and one line feed. Then the server closes
//! its end. A notice is taken only once the pipe is closed and only if every byte read is exactly
//! that: anything shorter, longer (a second notice included), of another version or with another
//! generation form is not a notice, and the generation stays unverified. No token, key, path or any
//! content of a vault is in it.

use crate::settings::is_instance_id;

/// The tag and its version, then one space.
pub const TAG: &[u8] = b"MCGEN/1 ";
/// The whole notice: the tag, a canonical UUID (36 bytes) and a line feed.
pub const NOTICE_LEN: usize = TAG.len() + 36 + 1;
/// The command-line flag that carries the inherited write end.
pub const FLAG: &str = "--generation-notice-handle";

/// The generation `bytes` (everything read until the pipe was closed) name, or `None` when they
/// are not exactly one notice.
pub fn parse(bytes: &[u8]) -> Option<String> {
    if bytes.len() != NOTICE_LEN || !bytes.starts_with(TAG) || bytes[NOTICE_LEN - 1] != b'\n' {
        return None;
    }
    let generation = std::str::from_utf8(&bytes[TAG.len()..NOTICE_LEN - 1]).ok()?;
    // The same canonical rule as an instance id: version 4, lower case, hyphenated.
    is_instance_id(generation).then(|| generation.to_owned())
}

/// What a child's notice channel holds when it is looked at (`ManagedChild::poll_notice`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticePoll {
    /// Nothing final yet: the pipe is open (and what was read so far is not too long).
    Waiting,
    /// The pipe was closed after exactly one valid notice.
    Generation(String),
    /// The pipe was closed after something that is not exactly one notice, more than one notice's
    /// length came, or the pipe could not be read. Final: nothing more is read.
    Invalid,
    /// This child has no notice channel (or it was already given up).
    Absent,
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

    fn notice(generation: &str) -> Vec<u8> {
        let mut bytes = TAG.to_vec();
        bytes.extend_from_slice(generation.as_bytes());
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn exactly_one_notice_of_this_version_with_a_canonical_generation_is_taken() {
        assert_eq!(NOTICE_LEN, 45);
        assert_eq!(parse(&notice(G)), Some(G.to_owned()));
        let twice = [notice(G), notice(G)].concat();
        let mut other_version = notice(G);
        other_version[6] = b'2';
        let mut crlf = notice(G);
        crlf.insert(NOTICE_LEN - 1, b'\r');
        let mut no_newline = notice(G);
        no_newline.pop();
        let mut extra = notice(G);
        extra.push(b'x');
        for bad in [
            Vec::new(),
            b"MCGEN/1 ".to_vec(),
            notice(G)[..NOTICE_LEN - 2].to_vec(),
            no_newline,
            extra,
            twice,
            other_version,
            crlf,
            notice(&G.to_uppercase()),
            notice("7c9e6679-7425-30de-944b-e07fc1f90ae7"), // version 3
            notice("7c9e6679-7425-40de-c44b-e07fc1f90ae7"), // not RFC 4122
            notice("7c9e6679x7425-40de-944b-e07fc1f90ae7"),
            notice("{c9e6679-7425-40de-944b-e07fc1f90ae}"),
            [b"mcgen/1 ".as_slice(), G.as_bytes(), b"\n"].concat(),
            [b"MCGEN/1\t".as_slice(), G.as_bytes(), b"\n"].concat(),
            [TAG, "７c9e6679-7425-40de-944b-e07fc1f90a".as_bytes(), b"\n"].concat(),
        ] {
            assert_eq!(parse(&bad), None, "{:?}", String::from_utf8_lossy(&bad));
        }
    }
}
