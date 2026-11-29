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

impl Settings {
    pub fn validate(&self) -> Result<(), SettingsError> {
        match self.version {
            VERSION => {}
            LEGACY_VERSION => return Err(SettingsError::Legacy),
            other => return Err(SettingsError::UnknownVersion(other)),
        }
        if self.instances.len() > MAX_INSTANCES {
            return Err(SettingsError::Invalid("instances"));
        }
        for (at, instance) in self.instances.iter().enumerate() {
            instance.validate()?;
            let earlier = &self.instances[..at];
            if earlier.iter().any(|other| other.id == instance.id) {
                return Err(SettingsError::Invalid("duplicate_id"));
            }
            if earlier
                .iter()
                .any(|other| other.listen_port == instance.listen_port)
            {
                return Err(SettingsError::Invalid("duplicate_port"));
            }
            // Two items of one menu that read the same cannot be told apart by the person choosing.
            if earlier
                .iter()
                .any(|other| other.name.to_lowercase() == instance.name.to_lowercase())
            {
                return Err(SettingsError::Invalid("duplicate_name"));
            }
        }
        Ok(())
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

/// The settings in `app_dir`: the defaults if, and only if, the file does not exist.
pub fn load(app_dir: &Path) -> Result<Settings, SettingsError> {
    let file = match fs::File::open(path(app_dir)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(_) => return Err(SettingsError::Io),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SettingsError::Io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(SettingsError::TooLarge);
    }
    Settings::parse(&bytes)
}

/// Writes `settings` atomically (a temporary file, flushed, then renamed over the old one). It
/// refuses when a file is already there that `load` would refuse: version 1, an unknown version or
/// an invalid file is the user's to look at, not for the tray to replace.
pub fn save(app_dir: &Path, settings: &Settings) -> Result<(), SettingsError> {
    settings.validate()?;
    match load(app_dir) {
        Ok(_) => {}
        Err(SettingsError::Io) => return Err(SettingsError::Io),
        Err(_) => return Err(SettingsError::WouldOverwrite),
    }
    let bytes = serde_json::to_vec_pretty(settings).map_err(|_| SettingsError::Invalid("json"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(SettingsError::TooLarge);
    }
    fs::create_dir_all(app_dir).map_err(|_| SettingsError::Io)?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let temp = app_dir.join(format!("tray-settings.{}.{unique}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        replace(&temp, &path(app_dir))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|_| SettingsError::Io)
}

#[cfg(windows)]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated and live for the call.
    let moved = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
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

    #[test]
    fn a_target_is_the_same_whatever_its_case_or_slashes() {
        assert!(same_target(r"C:\V\a.sqlite3", "c:/v/A.SQLITE3"));
        assert!(!same_target(r"C:\V\a.sqlite3", r"C:\V\b.sqlite3"));
    }
}
