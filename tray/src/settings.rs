//! `tray-settings.json`: the tray's own settings, in the application directory beside `config.json`,
//! `policy.json` and `mcp-publications.json`, none of which the tray reads for its own use or writes.
//!
//! Version 2 (Issue #105, Slice 2B): the tray's own logon start, and a list of MCP server instances,
//! each with its permanent instance id, its label, its target vault, its loopback port, its extra
//! Host names and whether the tray starts it. The file holds no approval and no token: whether an
//! instance may read its target is the Native Host's approval (`mcp-publications.json`), checked by
//! `memocampus-mcp` itself at every start. Editing this file approves nothing.
//!
//! Fail closed (Issue #67): a file that is missing is the only case that yields the defaults (no
//! instance at all: none is made up and no vault is chosen). A file that cannot be read, is not valid
//! (one bad instance makes the whole file invalid: nothing of it is taken), has an unknown field, is
//! the old version 1 or names a version this build does not know is an error, and nothing is started
//! on guessed values. A save never overwrites such a file either.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "tray-settings.json";
pub const VERSION: u64 = 2;
/// The version Issue #67 wrote (one server, `follow_active` or `pinned`). Refused, never migrated
/// silently, never rewritten.
pub const LEGACY_VERSION: u64 = 1;
/// The usual port of `memocampus-mcp --transport streamable-http` (a suggestion, never a default:
/// every instance names its port).
pub const DEFAULT_PORT: u16 = 8765;
/// `memocampus-mcp` takes at most this many `--allow-host` values.
pub const MAX_ALLOW_HOSTS: usize = 8;
/// Instances one tray manages. Far below the approvals file's 256 (`mcp_publication::MAX_APPROVALS`),
/// so every configured instance can hold an approval, and few enough for one menu.
pub const MAX_INSTANCES: usize = 32;
/// `memocampus-mcp --name`: 1 to 64 characters.
pub const MAX_NAME_CHARS: usize = 64;
/// `memocampus-mcp --description`: 1 to 256 characters.
pub const MAX_DESCRIPTION_CHARS: usize = 256;
/// A path Windows can name (32767 UTF-16 units at most).
const MAX_PATH_UNITS: usize = 32_767;
/// Enough for `MAX_INSTANCES` instances with every field at its limit in ordinary paths.
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_HOST_CHARS: usize = 260;

/// One MCP server instance. Its `id` is what the tray, the approvals and the token directory know it
/// by; the name is only shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    /// A version 4 UUID in its canonical lower-case form (`memocampus-mcp --instance`).
    pub id: String,
    /// What the menu shows, and `memocampus-mcp --name`.
    pub name: String,
    /// `memocampus-mcp --description`, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The target vault, an absolute path on a local drive (`memocampus-mcp --vault`). It selects
    /// nothing and approves nothing: the server reads it only under the instance's approval.
    pub vault_path: String,
    /// `memocampus-mcp --listen 127.0.0.1:<port>`. Never another port.
    pub listen_port: u16,
    pub allow_hosts: Vec<String>,
    /// Whether the tray starts this instance when the tray itself starts.
    pub server_autostart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: u64,
    /// The tray's own start at Windows logon (the Run key), not any instance's.
    pub autostart: bool,
    pub instances: Vec<Instance>,
}

impl Default for Settings {
    /// No instance: the tray starts no server until the user names one.
    fn default() -> Self {
        Self {
            version: VERSION,
            autostart: true,
            instances: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    /// The file or its directory cannot be read now.
    Io,
    TooLarge,
    /// Not JSON, a wrong type, an unknown field, or a value that is out of range.
    Invalid(&'static str),
    /// The version 1 file of Issue #67: it must be updated to version 2 by the user (or a later
    /// release's explicit migration). Never interpreted, never rewritten.
    Legacy,
    /// A `version` other than the ones this build knows. Never rewritten.
    UnknownVersion(u64),
    /// A save refused because the file there is not a settings file this build understands.
    WouldOverwrite,
}

impl SettingsError {
    /// A fixed code for the log and the menu; never a path or a value from the file.
    pub fn code(&self) -> String {
        match self {
            Self::Io => "settings_io".into(),
            Self::TooLarge => "settings_too_large".into(),
            Self::Invalid(why) => format!("settings_invalid_{why}"),
            Self::Legacy => "settings_v1_needs_update".into(),
            Self::UnknownVersion(_) => "settings_unknown_version".into(),
            Self::WouldOverwrite => "settings_would_overwrite".into(),
        }
    }
}

/// The application directory, as `memocampus-mcp` and the Native Host resolve it:
/// `MEMOCAMPUS_APP_DIR`, else `%LOCALAPPDATA%\Memocampus`; only an absolute path.
pub fn app_dir() -> Option<PathBuf> {
    let non_empty = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let dir = non_empty("MEMOCAMPUS_APP_DIR")
        .or_else(|| non_empty("LOCALAPPDATA").map(|base| base.join("Memocampus")))?;
    dir.is_absolute().then_some(dir)
}

pub fn path(app_dir: &Path) -> PathBuf {
    app_dir.join(FILE_NAME)
}

/// Whether `text` is a version 4 UUID in its canonical form: lower-case hex, hyphenated 8-4-4-4-12,
/// version 4, RFC 4122 variant. The same rule as `mcp_publication::InstanceId::parse`, so an id the
/// tray accepts is one directory name and never another path.
pub fn is_instance_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
        })
        && bytes[14] == b'4'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
}

/// A character a label may not hold, as `memocampus-mcp` decides it (`hidden` in its `main.rs`):
/// control characters, separators, bidi controls, zero-width characters, the soft hyphen, the byte
/// order mark and the tag characters.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// A label `memocampus-mcp` accepts: 1..=`max` characters, no leading or trailing blank, nothing
/// hidden. Refused, never cleaned.
pub fn is_label(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.chars().count() <= max
        && text.trim() == text
        && !text.chars().any(hidden)
}

/// A DOS device name (`NUL`, `CON`, `COM1`, `LPT1`, ...) as a path component.
fn is_device_name(component: &str) -> bool {
    let stem = component
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit())
        || matches!(
            component
                .to_uppercase()
                .split(['.', ':'])
                .next()
                .map(|stem| stem.trim_end_matches(' ')),
            Some("COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³")
        )
}

/// Whether `path` is, as written, on a drive letter (`C:\...` or `\\?\C:\...`) and names no DOS
/// device: the rule `memocampus-mcp --vault` applies (`mcp_publication::is_local_form`), decided from
/// the text alone. A network, device or volume path is refused here before anything is started.
#[cfg(windows)]
pub fn is_local_form(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let on_drive = matches!(
        components.next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    on_drive
        && path.is_absolute()
        && components.all(|component| match component {
            Component::Normal(name) => !is_device_name(&name.to_string_lossy()),
            _ => true,
        })
}

#[cfg(not(windows))]
pub fn is_local_form(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|component| !matches!(component, std::path::Component::Normal(name) if is_device_name(&name.to_string_lossy())))
}

/// Two target paths name the same place, compared as Windows compares names (case-folded, either
/// slash). Used only to tell whether a target changed; the server compares files, not names.
pub fn same_target(a: &str, b: &str) -> bool {
    let key = |text: &str| text.replace('/', "\\").to_lowercase();
    key(a) == key(b)
}

fn is_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// An allowed Host as `memocampus-mcp` reads it (`mcp-server/src/http.rs`, `parse_allowed_host`,
/// Slice 2A; the same rule, copied, because the tray links no server code): `<dns name>:<port>`,
/// at least two labels of `[a-z0-9-]` (case-insensitive), a top-level label that is not all digits
/// (so no IP address), no trailing dot, no `*`, and a port from 1 to 65535 written without a sign
/// or a leading zero. Returns the name in lower case and the port. The server checks it again.
pub fn allowed_host(text: &str) -> Option<(String, u16)> {
    let (name, port) = text.rsplit_once(':')?;
    let port_is_canonical = !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && !port.starts_with('0');
    if !port_is_canonical {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    let name = name.to_ascii_lowercase();
    let labels: Vec<&str> = name.split('.').collect();
    let top = labels.last()?;
    let valid = name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|label| is_dns_label(label))
        && !top.bytes().all(|byte| byte.is_ascii_digit());
    valid.then_some((name, port))
}

/// At most `MAX_ALLOW_HOSTS`, each one the server accepts, none twice (case-insensitively, as the
/// server compares them): a file the server would refuse at its start is refused here already.
fn valid_hosts(hosts: &[String]) -> bool {
    let mut seen = Vec::new();
    hosts.len() <= MAX_ALLOW_HOSTS
        && hosts.iter().all(|host| {
            // The length bound also keeps the log and the command line short.
            let Some(parsed) = (host.len() <= MAX_HOST_CHARS)
                .then(|| allowed_host(host))
                .flatten()
            else {
                return false;
            };
            if seen.contains(&parsed) {
                return false;
            }
            seen.push(parsed);
            true
        })
}

impl Instance {
    /// This instance on its own; what must differ between instances is checked by `Settings`.
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !is_instance_id(&self.id) {
            return Err(SettingsError::Invalid("instance_id"));
        }
        if !is_label(&self.name, MAX_NAME_CHARS) {
            return Err(SettingsError::Invalid("name"));
        }
        if let Some(description) = &self.description {
            if !is_label(description, MAX_DESCRIPTION_CHARS) {
                return Err(SettingsError::Invalid("description"));
            }
        }
        let path = Path::new(&self.vault_path);
        if self.vault_path.contains('\0')
            || self.vault_path.encode_utf16().count() > MAX_PATH_UNITS
            || !path.is_absolute()
            || !is_local_form(path)
        {
            return Err(SettingsError::Invalid("vault_path"));
        }
        if self.listen_port == 0 {
            return Err(SettingsError::Invalid("listen_port"));
        }
        if !valid_hosts(&self.allow_hosts) {
            return Err(SettingsError::Invalid("allow_hosts"));
        }
        Ok(())
    }

    /// The command-line arguments that start `memocampus-mcp` for this instance. The management
    /// channel's flag is added by the launcher, which owns that handle. No token, ever: the server
    /// reads its own from the instance's directory.
    pub fn server_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "--instance".into(),
            self.id.as_str().into(),
            "--vault".into(),
            self.vault_path.as_str().into(),
            "--name".into(),
            self.name.as_str().into(),
        ];
        if let Some(description) = &self.description {
            args.push("--description".into());
            args.push(description.into());
        }
        args.extend([
            "--transport".into(),
            "streamable-http".into(),
            "--listen".into(),
            format!("127.0.0.1:{}", self.listen_port).into(),
        ]);
        for host in &self.allow_hosts {
            args.push("--allow-host".into());
            args.push(host.into());
        }
        args
    }

    /// The URL a client connects to. Never with a token in it.
    pub fn endpoint(&self) -> String {
        endpoint(self.listen_port)
    }
}

/// `http://127.0.0.1:<port>/mcp`.
pub fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// What a validation refused, and where: the instance (its place in the list) it refused, when the
/// rule is about one (Issue #105, Slice 2C-4: the settings dialog shows it and goes to it). The rules
/// are `Settings::validate`'s own; this only says where they failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub instance: Option<usize>,
    pub error: SettingsError,
}

impl Settings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        self.locate().map_err(|refusal| refusal.error)
    }

    /// `validate`, saying which instance a refusal is about (the same rules, in the same order).
    pub fn locate(&self) -> Result<(), Refusal> {
        let whole = |error| Refusal {
            instance: None,
            error,
        };
        match self.version {
            VERSION => {}
            LEGACY_VERSION => return Err(whole(SettingsError::Legacy)),
            other => return Err(whole(SettingsError::UnknownVersion(other))),
        }
        if self.instances.len() > MAX_INSTANCES {
            return Err(whole(SettingsError::Invalid("instances")));
        }
        for (at, instance) in self.instances.iter().enumerate() {
            let here = |error| Refusal {
                instance: Some(at),
                error,
            };
            instance.validate().map_err(here)?;
            let earlier = &self.instances[..at];
            if earlier.iter().any(|other| other.id == instance.id) {
                return Err(here(SettingsError::Invalid("duplicate_id")));
            }
            if earlier
                .iter()
                .any(|other| other.listen_port == instance.listen_port)
            {
                return Err(here(SettingsError::Invalid("duplicate_port")));
            }
            // Two items of one menu that read the same cannot be told apart by the person choosing.
            if earlier
                .iter()
                .any(|other| other.name.to_lowercase() == instance.name.to_lowercase())
            {
                return Err(here(SettingsError::Invalid("duplicate_name")));
            }
        }
        Ok(())
    }

    /// Everything a save checks before it writes (Slice 2C-4): `locate`'s rules, and that the file
    /// it would write is within the size `load` reads. Returns the bytes to write.
    pub fn check(&self) -> Result<Vec<u8>, Refusal> {
        self.locate()?;
        let whole = |error| Refusal {
            instance: None,
            error,
        };
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|_| whole(SettingsError::Invalid("json")))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(whole(SettingsError::TooLarge));
        }
        Ok(bytes)
    }

    /// Parses and validates the bytes of a settings file.
    pub fn parse(bytes: &[u8]) -> Result<Self, SettingsError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| SettingsError::Invalid("json"))?;
        // The version first, so an older or newer file is reported as such rather than as
        // "unknown field".
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(VERSION) => {}
            Some(LEGACY_VERSION) => return Err(SettingsError::Legacy),
            Some(other) => return Err(SettingsError::UnknownVersion(other)),
            None => return Err(SettingsError::Invalid("version")),
        }
        let settings: Self =
            serde_json::from_value(value).map_err(|_| SettingsError::Invalid("fields"))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn instance(&self, id: &str) -> Option<&Instance> {
        self.instances.iter().find(|instance| instance.id == id)
    }
}

/// What is on disk (Slice 2C-4): no file, or a valid one. A file that is there and cannot be used
/// is an error, never either of these. The settings dialog keeps the one it was opened on as the
/// basis of its draft, so that "there was no file" and "the file went away" stay two things.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disk {
    Missing,
    Present(Settings),
}

impl Disk {
    /// The settings in force for it: the defaults when there is no file.
    pub fn settings(&self) -> Settings {
        match self {
            Disk::Missing => Settings::default(),
            Disk::Present(settings) => settings.clone(),
        }
    }
}

/// The file in `app_dir` as it is now (`Disk::Missing` if, and only if, it does not exist).
pub fn read(app_dir: &Path) -> Result<Disk, SettingsError> {
    let file = match fs::File::open(path(app_dir)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Disk::Missing),
        Err(_) => return Err(SettingsError::Io),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SettingsError::Io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(SettingsError::TooLarge);
    }
    Settings::parse(&bytes).map(Disk::Present)
}

/// The settings in `app_dir`: the defaults if, and only if, the file does not exist.
pub fn load(app_dir: &Path) -> Result<Settings, SettingsError> {
    read(app_dir).map(|disk| disk.settings())
}

/// Writes `settings` atomically (a temporary file, flushed, then renamed over the old one). It
/// refuses when a file is already there that `load` would refuse: version 1, an unknown version or
/// an invalid file is the user's to look at, not for the tray to replace.
pub fn save(app_dir: &Path, settings: &Settings) -> Result<(), SettingsError> {
    let bytes = settings.check().map_err(|refusal| refusal.error)?;
    match load(app_dir) {
        Ok(_) => {}
        Err(SettingsError::Io) => return Err(SettingsError::Io),
        Err(_) => return Err(SettingsError::WouldOverwrite),
    }
    let temp = write_temp(app_dir, "tray-settings", &bytes).map_err(|_| SettingsError::Io)?;
    put_in_place(temp, app_dir, Place::Replace).map_err(|_| SettingsError::Io)
}

/// A temporary file this process made (its `create_new` succeeded) and has closed: the only path
/// a save ever removes (review round 1, S2C4-02). A name that was taken already belongs to someone
/// else and is never touched. (A program of the same user that replaces our file under our name
/// after we made it is not defended against: what is removed is the name we created.)
pub(crate) struct TempFile(PathBuf);

impl TempFile {
    /// Removes it (it was not put in place).
    pub(crate) fn discard(self) {
        let _ = fs::remove_file(&self.0);
    }

    pub(crate) fn place(self, target: &Path, replace_existing: bool) -> io::Result<()> {
        let result = rename(&self.0, target, replace_existing);
        if result.is_err() {
            self.discard();
        }
        result
    }
}

/// How many names a save tries for its temporary file before it gives up.
const TEMP_NAMES: u64 = 16;
/// A number per temporary name in this process: names never repeat within it.
static TEMP_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Candidate names of a temporary file beside the settings file (same directory, so the rename is
/// one volume's): the process, the time and a number of this process; `TEMP_NAMES` at most.
fn temp_names<'a>(app_dir: &'a Path, stem: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    (0..TEMP_NAMES).map(move |_| {
        let number = TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        app_dir.join(format!(
            "{stem}.{}.{nanos}.{number}.tmp",
            std::process::id()
        ))
    })
}

/// Writes `bytes` to a new temporary file beside the settings file, flushed to the disk.
pub(crate) fn write_temp(app_dir: &Path, stem: &str, bytes: &[u8]) -> io::Result<TempFile> {
    fs::create_dir_all(app_dir)?;
    write_temp_in(temp_names(app_dir, stem), bytes, |file, bytes| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

/// The first of `names` that can be created new (`create_new`; a name taken already is passed
/// over, never opened, never removed), with `bytes` written by `write`. The file is closed before
/// anything else is done with it; one this made and could not write is removed again.
fn write_temp_in(
    names: impl IntoIterator<Item = PathBuf>,
    bytes: &[u8],
    write: impl Fn(&mut fs::File, &[u8]) -> io::Result<()>,
) -> io::Result<TempFile> {
    for name in names {
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&name)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let written = write(&mut file, bytes);
        drop(file);
        let temp = TempFile(name);
        return match written {
            Ok(()) => Ok(temp),
            Err(error) => {
                temp.discard();
                Err(error)
            }
        };
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for a temporary file",
    ))
}

/// How a temporary file is put in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Over the settings file (it exists: the basis was a file).
    Replace,
    /// Only where there is none (the basis was "no file", review round 1, S2C4-10a): a file made
    /// meanwhile is never replaced.
    New,
}

/// Renames the temporary file to the settings file (`MoveFileExW`, written through; replacing an
/// existing one only for `Place::Replace`). On an error it is removed; the old file is whole (the
/// rename is atomic). On success nothing is removed (the temporary name is gone).
fn put_in_place(temp: TempFile, app_dir: &Path, place: Place) -> io::Result<()> {
    if crate::fault::take(crate::fault::Fault::SettingsReplaceFail) {
        temp.discard();
        Err(io::Error::other("self-test: the replace fails"))
    } else {
        temp.place(&path(app_dir), place == Place::Replace)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: runs between the comparison and the rename (what another program could do there).
    static BEFORE_PLACE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Why a save from the settings dialog was not done (Slice 2C-4): what is on disk is not the
/// basis the draft was made from. Nothing was written, nothing merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    /// A valid file, other than the basis (compared as settings: spacing and order of the JSON's
    /// own text do not count).
    Changed,
    /// The basis was a file, and there is none now: never taken as "create a new one".
    Removed,
    /// The basis was "no file", and one was made meanwhile.
    Created,
    /// A file that cannot be used (its code: not JSON, version 1, an unknown version, invalid,
    /// too large): never overwritten.
    Unusable(String),
    /// The file cannot be read now: never taken as empty.
    Unreadable,
}

/// What became of a save from the settings dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Written, and in place.
    Saved,
    /// The settings were refused by the rules (`Settings::check`): nothing was written.
    Refused(Refusal),
    /// What is on disk is not the basis: nothing was written.
    Conflict(Conflict),
    /// The write failed, and the file on disk is the basis, whole: nothing changed.
    Failed,
    /// The write failed, and what is on disk now is neither the basis nor what was written (or it
    /// cannot be read): whether the save took is not known. Never said to be "not saved".
    Unknown,
}

/// Saves `next` over the file in `app_dir` only if what is on disk is still `basis` (Slice 2C-4).
///
/// In order: `next` is checked (`Settings::check`); the new file is written to a temporary file
/// and flushed; **then** the file on disk is read and compared with `basis`, and only if it is
/// the same is the temporary file renamed over it at once. The comparison is as late as it can be:
/// nothing but the rename is left between it and the replacement. That is not a compare-and-swap:
/// a program that writes the file in that short interval, and does not take part in any lock of
/// this tray, is not seen. The tray's own writes are one at a time (they are all made by its one
/// operations thread).
///
/// After a failed rename the file is read again: the basis (whole) is `Failed`, what was written is
/// `Saved` (the rename took although it reported an error), anything else is `Unknown`.
pub fn save_over(app_dir: &Path, basis: &Disk, next: &Settings) -> SaveOutcome {
    save_over_using(app_dir, basis, next, |file, bytes| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

/// `save_over`, with the temporary file written (and flushed) by `write` (tests: a write or a
/// flush that fails).
fn save_over_using(
    app_dir: &Path,
    basis: &Disk,
    next: &Settings,
    write: impl Fn(&mut fs::File, &[u8]) -> io::Result<()>,
) -> SaveOutcome {
    let bytes = match next.check() {
        Ok(bytes) => bytes,
        Err(refusal) => return SaveOutcome::Refused(refusal),
    };
    let temp = fs::create_dir_all(app_dir)
        .and_then(|()| write_temp_in(temp_names(app_dir, "tray-settings"), &bytes, write));
    let Ok(temp) = temp else {
        // Nothing was replaced: whatever is there is as it was.
        return SaveOutcome::Failed;
    };
    let conflict = match (read(app_dir), basis) {
        (Err(SettingsError::Io), _) => Some(Conflict::Unreadable),
        (Err(error), _) => Some(Conflict::Unusable(error.code())),
        (Ok(Disk::Missing), Disk::Missing) => None,
        (Ok(Disk::Missing), Disk::Present(_)) => Some(Conflict::Removed),
        (Ok(Disk::Present(_)), Disk::Missing) => Some(Conflict::Created),
        (Ok(Disk::Present(now)), Disk::Present(base)) => {
            (now != *base).then_some(Conflict::Changed)
        }
    };
    if let Some(conflict) = conflict {
        temp.discard();
        return SaveOutcome::Conflict(conflict);
    }
    // Nothing to change (review round 1, S2C4-11): the file is, as just compared, what is asked.
    // Not written, and never classified after a rename that was not made.
    if matches!(basis, Disk::Present(base) if base == next) {
        temp.discard();
        return SaveOutcome::Saved;
    }
    #[cfg(test)]
    BEFORE_PLACE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let place = match basis {
        Disk::Missing => Place::New,
        Disk::Present(_) => Place::Replace,
    };
    match put_in_place(temp, app_dir, place) {
        Ok(()) => SaveOutcome::Saved,
        // The first save found a file made between its comparison and its rename: not replaced.
        Err(error) if place == Place::New && is_exists(&error) => {
            SaveOutcome::Conflict(Conflict::Created)
        }
        Err(_) => after_failed_replace(read(app_dir), basis, next),
    }
}

/// Whether a rename failed because its target exists.
fn is_exists(error: &io::Error) -> bool {
    // ERROR_FILE_EXISTS, ERROR_ALREADY_EXISTS
    error.kind() == io::ErrorKind::AlreadyExists || matches!(error.raw_os_error(), Some(80 | 183))
}

/// What a failed rename left, from the file read again after it. Never reached for a save that
/// changes nothing (`save_over` answers that one before any rename), so "the file is what was
/// asked" here means the rename took although it reported an error.
fn after_failed_replace(
    now: Result<Disk, SettingsError>,
    basis: &Disk,
    next: &Settings,
) -> SaveOutcome {
    match now {
        Ok(Disk::Present(now)) if now == *next => SaveOutcome::Saved,
        Ok(now) if now == *basis => SaveOutcome::Failed,
        _ => SaveOutcome::Unknown,
    }
}

#[cfg(windows)]
fn rename(from: &Path, to: &Path, replace_existing: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    let flags = if replace_existing {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    // SAFETY: both are NUL-terminated and live for the call.
    let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn rename(from: &Path, to: &Path, replace_existing: bool) -> io::Result<()> {
    if !replace_existing && to.exists() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    pub const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "memocampus-tray-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(dir: &Dir, text: &str) {
        fs::write(path(&dir.0), text).unwrap();
    }

    fn instance(id: &str, name: &str, port: u16) -> Instance {
        Instance {
            id: id.into(),
            name: name.into(),
            description: None,
            vault_path: format!(r"C:\Vaults\{name}.sqlite3"),
            listen_port: port,
            allow_hosts: Vec::new(),
            server_autostart: true,
        }
    }

    fn two() -> Settings {
        Settings {
            instances: vec![instance(A, "Personal", 8765), instance(B, "Work", 8766)],
            ..Settings::default()
        }
    }

    /// The JSON of one instance with `field` replaced by `value` (raw JSON).
    fn file_with(field: &str, value: &str) -> String {
        let mut instance = serde_json::json!({
            "id": A, "name": "Personal", "vault_path": "C:\\Vaults\\p.sqlite3",
            "listen_port": 8765, "allow_hosts": [], "server_autostart": true
        });
        instance[field] = serde_json::from_str(value).unwrap();
        serde_json::json!({"version": 2, "autostart": true, "instances": [instance]}).to_string()
    }

    #[test]
    fn a_missing_file_is_the_only_way_to_get_the_defaults_and_they_name_no_instance() {
        let dir = Dir::new("missing");
        let settings = load(&dir.0).unwrap();
        assert_eq!(settings, Settings::default());
        assert_eq!(settings.version, 2);
        assert!(settings.autostart);
        assert!(settings.instances.is_empty(), "no instance is made up");
        // A directory that is not there at all is the same case; nothing is created by looking.
        assert_eq!(load(&dir.0.join("nowhere")).unwrap(), Settings::default());
        assert!(!path(&dir.0).exists());
    }

    #[test]
    fn the_documented_file_round_trips_with_several_instances() {
        let dir = Dir::new("roundtrip");
        write(
            &dir,
            &format!(
                r#"{{"version":2,"autostart":false,"instances":[
                {{"id":"{A}","name":"Personal","description":"Personal browsing history",
                  "vault_path":"D:\\Vaults\\personal.sqlite3","listen_port":8765,
                  "allow_hosts":[],"server_autostart":true}},
                {{"id":"{B}","name":"仕事 Work","vault_path":"C:\\Users\\ユーザー\\My Vaults\\w.sqlite3",
                  "listen_port":8766,"allow_hosts":["muse.example.ts.net:443"],"server_autostart":false}}]}}"#
            ),
        );
        let settings = load(&dir.0).unwrap();
        assert!(!settings.autostart);
        assert_eq!(settings.instances.len(), 2);
        assert_eq!(
            settings.instances[0].description.as_deref(),
            Some("Personal browsing history")
        );
        assert_eq!(settings.instances[1].name, "仕事 Work");
        assert!(!settings.instances[1].server_autostart);
        save(&dir.0, &settings).unwrap();
        assert_eq!(load(&dir.0).unwrap(), settings);
        // An empty list is valid.
        save(&dir.0, &Settings::default()).unwrap();
        assert!(load(&dir.0).unwrap().instances.is_empty());
    }

    #[test]
    fn the_file_holds_no_approval_and_no_token() {
        let text = serde_json::to_string(&two()).unwrap().to_lowercase();
        for word in [
            "token",
            "approv",
            "generation",
            "secret",
            "key",
            "follow_active",
        ] {
            assert!(!text.contains(word), "{word}: {text}");
        }
        // And a file that tries to carry one is refused (an unknown field).
        for field in ["token", "approval", "generation"] {
            let mut value: serde_json::Value =
                serde_json::from_str(&file_with("name", "\"x\"")).unwrap();
            value["instances"][0][field] = serde_json::json!("x");
            assert_eq!(
                Settings::parse(value.to_string().as_bytes()).unwrap_err(),
                SettingsError::Invalid("fields"),
                "{field}"
            );
        }
    }

    #[test]
    fn every_bad_file_is_refused_and_none_becomes_the_defaults() {
        let dir = Dir::new("bad");
        let cases: Vec<(String, SettingsError)> = vec![
            ("".into(), SettingsError::Invalid("json")),
            ("not json".into(), SettingsError::Invalid("json")),
            ("[]".into(), SettingsError::Invalid("version")),
            (
                r#"{"autostart":true,"instances":[]}"#.into(),
                SettingsError::Invalid("version"),
            ),
            (
                r#"{"version":3,"autostart":true,"instances":[]}"#.into(),
                SettingsError::UnknownVersion(3),
            ),
            (
                r#"{"version":"2","autostart":true,"instances":[]}"#.into(),
                SettingsError::Invalid("version"),
            ),
            // An unknown field is never dropped silently, at the top or in an instance.
            (
                r#"{"version":2,"autostart":true,"instances":[],"extra":1}"#.into(),
                SettingsError::Invalid("fields"),
            ),
            (
                r#"{"version":2,"instances":[]}"#.into(),
                SettingsError::Invalid("fields"),
            ),
            (
                file_with("id", "\"not-a-uuid\""),
                SettingsError::Invalid("instance_id"),
            ),
            (
                file_with("id", "\"0F8FAD5B-D9CB-469F-A165-70867728950E\""),
                SettingsError::Invalid("instance_id"),
            ),
            (
                // Version 1 UUID.
                file_with("id", "\"0f8fad5b-d9cb-169f-a165-70867728950e\""),
                SettingsError::Invalid("instance_id"),
            ),
            (
                file_with("listen_port", "0"),
                SettingsError::Invalid("listen_port"),
            ),
            (
                file_with("listen_port", "70000"),
                SettingsError::Invalid("fields"),
            ),
            (
                file_with("listen_port", "-1"),
                SettingsError::Invalid("fields"),
            ),
            (file_with("name", "\"\""), SettingsError::Invalid("name")),
            (
                file_with("description", "\"\""),
                SettingsError::Invalid("description"),
            ),
            (
                file_with("vault_path", "\"rel.sqlite3\""),
                SettingsError::Invalid("vault_path"),
            ),
            (
                file_with("server_autostart", "\"yes\""),
                SettingsError::Invalid("fields"),
            ),
            (
                file_with("vault_mode", "\"pinned\""),
                SettingsError::Invalid("fields"),
            ),
        ];
        for (text, expected) in cases {
            write(&dir, &text);
            assert_eq!(load(&dir.0).unwrap_err(), expected, "{text}");
        }
        // Too large.
        write(&dir, &" ".repeat(300_000));
        assert_eq!(load(&dir.0).unwrap_err(), SettingsError::TooLarge);
        // A directory in place of the file cannot be read.
        fs::remove_file(path(&dir.0)).unwrap();
        fs::create_dir(path(&dir.0)).unwrap();
        assert_eq!(load(&dir.0).unwrap_err(), SettingsError::Io);
    }

    #[test]
    fn instances_must_differ_in_id_port_and_name_and_are_bounded_in_number() {
        let mut settings = two();
        assert!(settings.validate().is_ok());
        settings.instances[1].id = A.into();
        assert_eq!(
            settings.validate(),
            Err(SettingsError::Invalid("duplicate_id"))
        );
        settings = two();
        settings.instances[1].listen_port = 8765;
        assert_eq!(
            settings.validate(),
            Err(SettingsError::Invalid("duplicate_port"))
        );
        settings = two();
        settings.instances[1].name = "personal".into();
        assert_eq!(
            settings.validate(),
            Err(SettingsError::Invalid("duplicate_name"))
        );
        // The same vault for two instances is allowed: each needs its own approval.
        settings = two();
        settings.instances[1].vault_path = settings.instances[0].vault_path.clone();
        assert!(settings.validate().is_ok());
        // At most MAX_INSTANCES.
        let id = |n: usize| format!("{n:08x}-0000-4000-8000-000000000000");
        let many = |count: usize| Settings {
            instances: (0..count)
                .map(|n| instance(&id(n), &format!("i{n}"), 9000 + n as u16))
                .collect(),
            ..Settings::default()
        };
        assert!(many(MAX_INSTANCES).validate().is_ok());
        assert_eq!(
            many(MAX_INSTANCES + 1).validate(),
            Err(SettingsError::Invalid("instances"))
        );
        // And the largest valid file fits the size limit, so it can be saved and read back.
        let mut big = many(MAX_INSTANCES);
        for instance in &mut big.instances {
            instance.description = Some("d".repeat(MAX_DESCRIPTION_CHARS));
            instance.name = format!("{}{}", instance.name, "n".repeat(MAX_NAME_CHARS - 4));
            instance.vault_path = format!(r"C:\{}\v.sqlite3", "p".repeat(240));
            // The longest Host names the server accepts: three 63-character labels and more,
            // 245 characters in all, with a five-digit port.
            let label = "x".repeat(63);
            instance.allow_hosts = (0..MAX_ALLOW_HOSTS)
                .map(|n| format!("h{n}.{label}.{label}.{label}.{}:65535", "e".repeat(50)))
                .collect();
        }
        assert!(big.validate().is_ok());
        assert!(serde_json::to_vec_pretty(&big).unwrap().len() as u64 <= MAX_FILE_BYTES);
    }

    #[test]
    fn only_a_canonical_v4_id_is_an_instance_id() {
        assert!(is_instance_id(A) && is_instance_id(B));
        for bad in [
            "",
            "0f8fad5b-d9cb-469f-a165-70867728950",
            "0f8fad5b-d9cb-469f-a165-70867728950e0",
            "0f8fad5bd9cb469fa16570867728950e",
            "{0f8fad5b-d9cb-469f-a165-70867728950e}",
            "0f8fad5b-d9cb-469f-c165-70867728950e",
            "0f8fad5b-d9cb-569f-a165-70867728950e",
            "0f8fad5b-d9cb-469f-a165-70867728950g",
            "0f8fad5b_d9cb_469f_a165_70867728950e",
            " 0f8fad5b-d9cb-469f-a165-70867728950",
        ] {
            assert!(!is_instance_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn labels_follow_the_servers_rule() {
        for good in [
            "Personal",
            "仕事用",
            "업무",
            "عمل",
            "a-b (c) ✓",
            &"x".repeat(64),
        ] {
            assert!(is_label(good, MAX_NAME_CHARS), "{good:?}");
        }
        for bad in [
            "",
            " lead",
            "trail ",
            "a\tb",
            "a\nb",
            "a\u{200B}b",
            "a\u{202E}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "a\u{061C}b",
            "a\u{00AD}b",
            "a\u{FEFF}b",
            "a\u{E0041}b",
            "a\u{7F}b",
            &"x".repeat(65),
        ] {
            assert!(!is_label(bad, MAX_NAME_CHARS), "{bad:?}");
        }
        assert!(is_label(&"d".repeat(256), MAX_DESCRIPTION_CHARS));
        assert!(!is_label(&"d".repeat(257), MAX_DESCRIPTION_CHARS));
    }

    #[test]
    #[cfg(windows)]
    fn only_a_path_on_a_local_drive_is_a_target() {
        for good in [
            r"C:\v.sqlite3",
            r"d:\Vaults\personal.sqlite3",
            r"\\?\C:\Users\x\v.sqlite3",
            r"C:\Users\ユーザー\My Vaults\v.sqlite3",
            r"C:\console\v.sqlite3",
        ] {
            assert!(is_local_form(Path::new(good)), "{good}");
        }
        for bad in [
            r"\\server\share\v.sqlite3",
            r"//server/share/v.sqlite3",
            r"\\?\UNC\server\share\v.sqlite3",
            r"\\.\C:\v.sqlite3",
            r"\\?\GLOBALROOT\Device\Mup\server\share\v.sqlite3",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\v.sqlite3",
            r"C:v.sqlite3",
            r"\v.sqlite3",
            r"v.sqlite3",
            r"C:\x\NUL",
            r"C:\x\com1.sqlite3",
            r"C:\x\CON ",
            r"C:\x\COM² ",
        ] {
            assert!(!is_local_form(Path::new(bad)), "{bad}");
            let mut one = instance(A, "Personal", 8765);
            one.vault_path = bad.into();
            assert_eq!(
                one.validate(),
                Err(SettingsError::Invalid("vault_path")),
                "{bad}"
            );
        }
    }

    /// The same cases as Slice 2A's `an_allowed_host_is_one_exact_dns_name_and_port`
    /// (`mcp-server/src/http.rs`): the tray accepts exactly what the server accepts.
    #[test]
    fn an_allowed_host_is_what_the_server_accepts_and_nothing_else() {
        for (text, name, port) in [
            (
                "i137.taild78809.ts.net:8443",
                "i137.taild78809.ts.net",
                8443,
            ),
            (
                "I137.TailD78809.TS.net:8443",
                "i137.taild78809.ts.net",
                8443,
            ),
            ("a-b.example:1", "a-b.example", 1),
            ("x.y:65535", "x.y", 65535),
        ] {
            assert_eq!(allowed_host(text), Some((name.to_owned(), port)), "{text}");
        }
        let long_label = format!("{}.ts.net:8443", "a".repeat(64));
        let long_name = format!("{}ts.net:8443", "abcdefghi.".repeat(25));
        for bad in [
            "",
            "i137.taild78809.ts.net",
            "i137.taild78809.ts.net:",
            ":8443",
            "i137.taild78809.ts.net:0",
            "i137.taild78809.ts.net:08443",
            "i137.taild78809.ts.net:+8443",
            "i137.taild78809.ts.net:65536",
            "i137.taild78809.ts.net:99999",
            "i137.taild78809.ts.net:8443x",
            "i137.taild78809.ts.net:84 43",
            "i137.taild78809.ts.net:8443:8443",
            "*.ts.net:8443",
            "*:8443",
            "*.taild78809.ts.net:8443",
            "i137.*.ts.net:8443",
            "ts.net:*",
            "localhost:8443",
            "net:8443",
            "1.2.3.4:8443",
            "127.0.0.1:8443",
            "[::1]:8443",
            "i137.taild78809.ts.net.:8443",
            ".i137.taild78809.ts.net:8443",
            "i137..ts.net:8443",
            "host_name.ts.net:8443",
            "-a.ts.net:8443",
            "a-.ts.net:8443",
            "http://i137.taild78809.ts.net:8443",
            "i137.taild78809.ts.net:8443/mcp",
            "user@i137.taild78809.ts.net:8443",
            " i137.taild78809.ts.net:8443",
            "i137.taild78809.ts.net :8443",
            "ｉ137.taild78809.ts.net:8443",
            &long_label,
            &long_name,
        ] {
            assert_eq!(allowed_host(bad), None, "{bad:?}");
            let mut one = instance(A, "Personal", 8765);
            one.allow_hosts = vec![bad.to_owned()];
            assert!(one.validate().is_err(), "{bad:?}");
        }
        // The same name in another case is the same Host: a duplicate, as the server sees it.
        let mut one = instance(A, "Personal", 8765);
        one.allow_hosts = vec!["a.example:443".into(), "A.Example:443".into()];
        assert!(one.validate().is_err());
        one.allow_hosts = vec!["a.example:443".into(), "a.example:8443".into()];
        assert!(one.validate().is_ok(), "another port is another Host");
    }

    #[test]
    fn allow_hosts_are_limited_and_cannot_inject_arguments() {
        let mut one = instance(A, "Personal", 8765);
        for bad in ["", "-x", "a b", "a\tb", "é.example:1"] {
            one.allow_hosts = vec![bad.to_owned()];
            assert!(one.validate().is_err(), "{bad:?}");
        }
        one.allow_hosts = vec!["a.example:1".into(), "a.example:1".into()];
        assert!(one.validate().is_err(), "a duplicate");
        one.allow_hosts = (1..=9).map(|n| format!("h{n}.example:1")).collect();
        assert!(one.validate().is_err(), "more than eight");
        one.allow_hosts.truncate(8);
        assert!(one.validate().is_ok());
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn each_instance_starts_with_its_own_id_target_port_and_label_and_never_a_token() {
        let mut work = instance(B, "仕事 Work", 8766);
        work.vault_path = r"C:\Users\ユーザー\My Vaults\w.sqlite3".into();
        work.description = Some("Work browsing, 2026".into());
        work.allow_hosts = vec!["a.example.net:8443".into(), "b.example.net:443".into()];
        assert_eq!(
            strings(work.server_args()),
            [
                "--instance",
                B,
                "--vault",
                r"C:\Users\ユーザー\My Vaults\w.sqlite3",
                "--name",
                "仕事 Work",
                "--description",
                "Work browsing, 2026",
                "--transport",
                "streamable-http",
                "--listen",
                "127.0.0.1:8766",
                "--allow-host",
                "a.example.net:8443",
                "--allow-host",
                "b.example.net:443",
            ]
        );
        let personal = strings(instance(A, "Personal", 8765).server_args());
        assert_eq!(
            personal,
            [
                "--instance",
                A,
                "--vault",
                r"C:\Vaults\Personal.sqlite3",
                "--name",
                "Personal",
                "--transport",
                "streamable-http",
                "--listen",
                "127.0.0.1:8765",
            ]
        );
        for args in [strings(work.server_args()), personal] {
            assert!(!args.iter().any(|a| a == "stdio" || a.contains("0.0.0.0")));
            assert!(!args.iter().any(|a| a.to_lowercase().contains("token")));
            assert!(!args.iter().any(|a| a.contains("follow") || a == "--pinned"));
        }
        assert_eq!(work.endpoint(), "http://127.0.0.1:8766/mcp");
    }

    #[test]
    fn a_version_1_file_is_refused_as_such_and_never_rewritten() {
        let dir = Dir::new("legacy");
        let v1 = r#"{"version":1,"autostart":true,"server_autostart":true,"listen_port":8765,
                "allow_hosts":[],"vault_mode":"follow_active","pinned_vault_path":null}"#;
        write(&dir, v1);
        assert_eq!(load(&dir.0).unwrap_err(), SettingsError::Legacy);
        assert_eq!(SettingsError::Legacy.code(), "settings_v1_needs_update");
        assert_eq!(
            save(&dir.0, &two()).unwrap_err(),
            SettingsError::WouldOverwrite
        );
        assert_eq!(
            save(&dir.0, &Settings::default()).unwrap_err(),
            SettingsError::WouldOverwrite
        );
        assert_eq!(fs::read_to_string(path(&dir.0)).unwrap(), v1);
        // A settings value that says version 1 is not written either.
        let old = Settings {
            version: 1,
            ..Settings::default()
        };
        fs::remove_file(path(&dir.0)).unwrap();
        assert_eq!(save(&dir.0, &old).unwrap_err(), SettingsError::Legacy);
        assert!(!path(&dir.0).exists());
    }

    #[test]
    fn save_writes_atomically_and_never_replaces_a_file_it_does_not_understand() {
        let dir = Dir::new("save");
        let mut settings = two();
        save(&dir.0, &settings).unwrap();
        assert_eq!(load(&dir.0).unwrap(), settings);
        // No temporary file is left behind.
        let left: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, [FILE_NAME]);
        // An update replaces it.
        settings.autostart = false;
        save(&dir.0, &settings).unwrap();
        assert!(!load(&dir.0).unwrap().autostart);
        // A newer version, and a file that is not valid, are kept byte for byte.
        for text in [
            "{\"version\":3,\"future\":true}",
            "garbage",
            &file_with("listen_port", "0"),
        ] {
            write(&dir, text);
            assert_eq!(
                save(&dir.0, &settings).unwrap_err(),
                SettingsError::WouldOverwrite
            );
            assert_eq!(fs::read_to_string(path(&dir.0)).unwrap(), *text);
        }
        // Invalid settings are not written at all.
        let mut bad = two();
        bad.instances[0].listen_port = 0;
        fs::remove_file(path(&dir.0)).unwrap();
        assert!(save(&dir.0, &bad).is_err());
        assert!(!path(&dir.0).exists());
    }

    #[test]
    fn it_never_touches_config_policy_or_the_approvals() {
        let dir = Dir::new("others");
        for name in ["config.json", "policy.json", "mcp-publications.json"] {
            fs::write(dir.0.join(name), name).unwrap();
        }
        save(&dir.0, &two()).unwrap();
        for name in ["config.json", "policy.json", "mcp-publications.json"] {
            assert_eq!(fs::read_to_string(dir.0.join(name)).unwrap(), name);
        }
        assert!(
            !dir.0.join("mcp").exists(),
            "no instance directory, no token"
        );
    }

    /// What is in the directory besides the settings file (no temporary file is ever left).
    fn others(dir: &Dir) -> Vec<String> {
        fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != FILE_NAME)
            .collect()
    }

    fn edited() -> Settings {
        let mut next = two();
        next.instances[0].listen_port = 9100;
        next
    }

    /// Slice 2C-4: a save over the basis the draft was made from.
    #[test]
    fn a_save_over_its_basis_takes_and_formatting_alone_is_no_conflict() {
        let dir = Dir::new("over-same");
        save(&dir.0, &two()).unwrap();
        let basis = read(&dir.0).unwrap();
        assert_eq!(basis, Disk::Present(two()));
        assert_eq!(save_over(&dir.0, &basis, &edited()), SaveOutcome::Saved);
        assert_eq!(load(&dir.0).unwrap(), edited());
        assert!(others(&dir).is_empty(), "{:?}", others(&dir));
        // The same settings written another way (compact, other field order, other spacing): no
        // conflict, the file is the same settings.
        let compact = serde_json::to_string(&edited()).unwrap();
        let reordered = compact.replacen("{\"version\":2,", "{ \"version\" : 2 ,\n", 1);
        write(&dir, &reordered);
        let basis = Disk::Present(edited());
        assert_eq!(save_over(&dir.0, &basis, &two()), SaveOutcome::Saved);
        assert_eq!(load(&dir.0).unwrap(), two());
    }

    #[test]
    fn a_change_made_meanwhile_is_a_conflict_and_nothing_is_written_or_merged() {
        let dir = Dir::new("over-changed");
        save(&dir.0, &two()).unwrap();
        let basis = read(&dir.0).unwrap();
        // Someone else changes a name (a meaningful change) in the file.
        let mut theirs = two();
        theirs.instances[1].name = "Work 2".into();
        save(&dir.0, &theirs).unwrap();
        let bytes = fs::read(path(&dir.0)).unwrap();
        assert_eq!(
            save_over(&dir.0, &basis, &edited()),
            SaveOutcome::Conflict(Conflict::Changed)
        );
        assert_eq!(fs::read(path(&dir.0)).unwrap(), bytes, "kept byte for byte");
        assert!(others(&dir).is_empty());
    }

    #[test]
    fn a_file_that_went_away_is_never_made_again_by_a_save() {
        let dir = Dir::new("over-removed");
        save(&dir.0, &two()).unwrap();
        let basis = read(&dir.0).unwrap();
        fs::remove_file(path(&dir.0)).unwrap();
        assert_eq!(
            save_over(&dir.0, &basis, &edited()),
            SaveOutcome::Conflict(Conflict::Removed)
        );
        assert!(!path(&dir.0).exists());
        assert!(others(&dir).is_empty());
    }

    #[test]
    fn no_file_is_a_basis_of_its_own_and_one_made_meanwhile_is_a_conflict() {
        // The first save, with no file there before or now: it is written.
        let dir = Dir::new("over-first");
        assert_eq!(read(&dir.0).unwrap(), Disk::Missing);
        assert_eq!(
            save_over(&dir.0, &Disk::Missing, &two()),
            SaveOutcome::Saved
        );
        assert_eq!(load(&dir.0).unwrap(), two());
        // No file when the draft was made, one now (even one with the defaults): a conflict.
        let dir = Dir::new("over-created");
        save(&dir.0, &Settings::default()).unwrap();
        let bytes = fs::read(path(&dir.0)).unwrap();
        assert_eq!(
            save_over(&dir.0, &Disk::Missing, &two()),
            SaveOutcome::Conflict(Conflict::Created)
        );
        assert_eq!(fs::read(path(&dir.0)).unwrap(), bytes);
        // And the other way round: an empty file list saved is not "no file".
        assert_ne!(Disk::Missing, Disk::Present(Settings::default()));
    }

    #[test]
    fn a_file_that_cannot_be_used_or_read_is_never_overwritten_by_a_save() {
        for (text, code) in [
            ("{ not json", "settings_invalid_json"),
            (
                r#"{"version":1,"autostart":true,"server_autostart":true,"listen_port":8765,"allow_hosts":[],"vault_mode":"follow_active","pinned_vault_path":null}"#,
                "settings_v1_needs_update",
            ),
            (
                r#"{"version":3,"autostart":true,"instances":[]}"#,
                "settings_unknown_version",
            ),
        ] {
            let dir = Dir::new("over-unusable");
            write(&dir, text);
            assert_eq!(
                save_over(&dir.0, &Disk::Present(two()), &edited()),
                SaveOutcome::Conflict(Conflict::Unusable(code.into())),
                "{text}"
            );
            assert_eq!(fs::read_to_string(path(&dir.0)).unwrap(), text);
            assert!(others(&dir).is_empty());
        }
        // A file that is valid JSON but breaks a rule.
        let dir = Dir::new("over-invalid");
        write(&dir, &file_with("listen_port", "0"));
        assert_eq!(
            save_over(&dir.0, &Disk::Present(two()), &edited()),
            SaveOutcome::Conflict(Conflict::Unusable("settings_invalid_listen_port".into()))
        );
        // Cannot be read (a directory where the file is): never taken as empty.
        let dir = Dir::new("over-unreadable");
        fs::create_dir(path(&dir.0)).unwrap();
        for basis in [Disk::Missing, Disk::Present(two())] {
            assert_eq!(
                save_over(&dir.0, &basis, &edited()),
                SaveOutcome::Conflict(Conflict::Unreadable)
            );
        }
        assert!(path(&dir.0).is_dir());
        assert!(others(&dir).is_empty());
    }

    #[test]
    fn settings_the_rules_refuse_are_not_written_at_all() {
        let dir = Dir::new("over-refused");
        save(&dir.0, &two()).unwrap();
        let bytes = fs::read(path(&dir.0)).unwrap();
        let mut bad = two();
        bad.instances[1].listen_port = 8765;
        assert_eq!(
            save_over(&dir.0, &Disk::Present(two()), &bad),
            SaveOutcome::Refused(Refusal {
                instance: Some(1),
                error: SettingsError::Invalid("duplicate_port")
            })
        );
        assert_eq!(fs::read(path(&dir.0)).unwrap(), bytes);
        assert!(others(&dir).is_empty());
    }

    #[test]
    fn a_failed_replace_keeps_the_old_file_whole_and_says_failed() {
        let dir = Dir::new("over-replace");
        save(&dir.0, &two()).unwrap();
        let basis = read(&dir.0).unwrap();
        let bytes = fs::read(path(&dir.0)).unwrap();
        // A read-only file cannot be replaced: the rename fails, and the file is the basis.
        let file = path(&dir.0);
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions.clone()).unwrap();
        let outcome = save_over(&dir.0, &basis, &edited());
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&file, permissions).unwrap();
        assert_eq!(outcome, SaveOutcome::Failed);
        assert_eq!(fs::read(path(&dir.0)).unwrap(), bytes);
        assert!(others(&dir).is_empty(), "{:?}", others(&dir));
    }

    // ---- Review round 1 (S2C4-02, S2C4-10a, S2C4-11) ----

    #[test]
    fn a_temporary_name_taken_already_is_never_opened_changed_or_removed() {
        let dir = Dir::new("temp-taken");
        let theirs = dir.0.join("theirs.tmp");
        fs::write(&theirs, "someone else's file").unwrap();
        let mine = dir.0.join("mine.tmp");
        let temp = write_temp_in([theirs.clone(), mine.clone()], b"ours", |file, bytes| {
            file.write_all(bytes)
        })
        .unwrap();
        assert_eq!(temp.0, mine);
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "someone else's file");
        assert_eq!(fs::read_to_string(&mine).unwrap(), "ours");
        // Every name taken: refused, nothing touched.
        let other = dir.0.join("other.tmp");
        fs::write(&other, "another one").unwrap();
        let refused = write_temp_in([theirs.clone(), other.clone()], b"x", |file, bytes| {
            file.write_all(bytes)
        });
        assert_eq!(
            refused.err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "someone else's file");
        assert_eq!(fs::read_to_string(&other).unwrap(), "another one");
    }

    #[test]
    fn a_temporary_file_that_cannot_be_written_or_flushed_is_ours_to_remove_and_only_ours() {
        let dir = Dir::new("temp-fail");
        let theirs = dir.0.join("theirs.tmp");
        fs::write(&theirs, "someone else's file").unwrap();
        let mine = dir.0.join("mine.tmp");
        for fail_at_sync in [false, true] {
            let result = write_temp_in([theirs.clone(), mine.clone()], b"ours", |file, bytes| {
                if fail_at_sync {
                    file.write_all(bytes)?;
                }
                Err(io::Error::other("the write or the flush fails"))
            });
            assert!(result.is_err());
            assert!(!mine.exists(), "the one this made is removed");
            assert_eq!(fs::read_to_string(&theirs).unwrap(), "someone else's file");
        }
        // Through a save: the settings file stays as it was, byte for byte.
        fs::remove_file(&theirs).unwrap();
        save(&dir.0, &two()).unwrap();
        let before = fs::read(path(&dir.0)).unwrap();
        let outcome = save_over_using(&dir.0, &Disk::Present(two()), &edited(), |file, b| {
            file.write_all(b)?;
            Err(io::Error::other("the flush fails"))
        });
        assert_eq!(outcome, SaveOutcome::Failed);
        assert_eq!(fs::read(path(&dir.0)).unwrap(), before);
        assert!(others(&dir).is_empty(), "{:?}", others(&dir));
    }

    /// S2C4-10a: the first save (no file when the draft was made) never replaces a file made
    /// between its comparison and its rename.
    #[test]
    fn a_file_made_between_the_comparison_and_the_first_saves_rename_is_never_replaced() {
        let dir = Dir::new("first-race");
        let file = path(&dir.0);
        let made = file.clone();
        BEFORE_PLACE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::write(&made, "made by another program").unwrap();
            }))
        });
        assert_eq!(
            save_over(&dir.0, &Disk::Missing, &two()),
            SaveOutcome::Conflict(Conflict::Created)
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "made by another program"
        );
        assert!(others(&dir).is_empty(), "{:?}", others(&dir));
    }

    #[test]
    fn a_save_that_changes_nothing_writes_nothing_and_is_saved() {
        let dir = Dir::new("no-change");
        let compact = serde_json::to_string(&two()).unwrap();
        write(&dir, &compact);
        assert_eq!(
            save_over(&dir.0, &Disk::Present(two()), &two()),
            SaveOutcome::Saved
        );
        assert_eq!(
            fs::read_to_string(path(&dir.0)).unwrap(),
            compact,
            "not rewritten"
        );
        assert!(others(&dir).is_empty());
    }

    /// After a rename that reported an error, the file is read again: only what it is decides.
    #[test]
    fn after_a_failed_replace_the_result_is_what_the_file_is_now() {
        let basis = Disk::Present(two());
        let next = edited();
        assert_eq!(
            after_failed_replace(Ok(Disk::Present(next.clone())), &basis, &next),
            SaveOutcome::Saved
        );
        assert_eq!(
            after_failed_replace(Ok(basis.clone()), &basis, &next),
            SaveOutcome::Failed
        );
        assert_eq!(
            after_failed_replace(Ok(Disk::Missing), &Disk::Missing, &next),
            SaveOutcome::Failed
        );
        let mut other = two();
        other.instances[1].name = "Someone else's".into();
        for now in [
            Ok(Disk::Present(other)),
            Ok(Disk::Missing),
            Err(SettingsError::Io),
            Err(SettingsError::Invalid("json")),
        ] {
            assert_eq!(
                after_failed_replace(now.clone(), &basis, &next),
                SaveOutcome::Unknown,
                "{now:?}"
            );
        }
    }

    #[test]
    fn locate_names_the_instance_a_rule_is_about_and_validate_is_the_same_rules() {
        let mut settings = two();
        settings.instances[1].name = "PERSONAL".into();
        assert_eq!(
            settings.locate(),
            Err(Refusal {
                instance: Some(1),
                error: SettingsError::Invalid("duplicate_name")
            })
        );
        assert_eq!(
            settings.validate(),
            Err(SettingsError::Invalid("duplicate_name"))
        );
        let too_many = Settings {
            instances: (0..=MAX_INSTANCES)
                .map(|n| {
                    instance(
                        &format!("{n:08x}-0000-4000-8000-000000000000"),
                        &format!("i{n}"),
                        9000 + n as u16,
                    )
                })
                .collect(),
            ..Settings::default()
        };
        assert_eq!(
            too_many.locate(),
            Err(Refusal {
                instance: None,
                error: SettingsError::Invalid("instances")
            })
        );
        assert!(two().check().is_ok());
    }

    #[test]
    fn a_target_is_the_same_whatever_its_case_or_slashes() {
        assert!(same_target(r"C:\V\a.sqlite3", "c:/v/A.SQLITE3"));
        assert!(!same_target(r"C:\V\a.sqlite3", r"C:\V\b.sqlite3"));
    }
}
