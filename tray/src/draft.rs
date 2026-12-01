//! What the settings dialog edits (Issue #105, Slice 2C-4), as pure data and pure functions: the
//! draft, apart from the saved settings and from what runs. Nothing here touches Windows, a file
//! or a channel; the dialog keeps one `Draft` per window, and only a save that took replaces its
//! basis (`rebase`).
//!
//! Three things are kept apart:
//! - the **draft**: what the person types, field by field, as text. It may be incomplete or not
//!   valid while it is typed (an empty name, a port that is not a number, a Host half written, no
//!   target yet): it is kept as typed and is never saved, applied or "corrected" by itself;
//! - the **basis**: the file the draft was made from (`settings::Disk`): the settings saved, or
//!   that there was no file. It changes only when a save from this draft took;
//! - what **runs**: the manager's record of each start (`manager::AppliedSettings`), never derived
//!   from either of the above.
//!
//! A draft becomes settings only through the rules of `settings` (`Draft::check`), the same ones
//! every reading of the file goes through; the one step before them is to read the port's text as
//! a number. An instance is its id, never its row, name or place.

use crate::settings::{self, Disk, Instance, Refusal, Settings, SettingsError};

/// A field the dialog edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Description,
    TargetVault,
    ListenPort,
    AllowHosts,
    ServerAutostart,
}

/// Every edited field, in the order the dialog shows them.
pub const FIELDS: [Field; 6] = [
    Field::Name,
    Field::Description,
    Field::TargetVault,
    Field::ListenPort,
    Field::AllowHosts,
    Field::ServerAutostart,
];

/// One instance as it is typed. The id is never edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftInstance {
    pub id: String,
    pub name: String,
    /// Empty: no description.
    pub description: String,
    /// Empty: no target chosen yet (refused by the rules, never made up).
    pub vault_path: String,
    pub port: String,
    /// One Host per line, as typed; an empty line is no Host.
    pub hosts: String,
    pub server_autostart: bool,
}

impl DraftInstance {
    pub fn from_saved(instance: &Instance) -> Self {
        Self {
            id: instance.id.clone(),
            name: instance.name.clone(),
            description: instance.description.clone().unwrap_or_default(),
            vault_path: instance.vault_path.clone(),
            port: instance.listen_port.to_string(),
            hosts: hosts_text(&instance.allow_hosts),
            server_autostart: instance.server_autostart,
        }
    }

    /// The text of a text field (`None` for the check box).
    pub fn text(&self, field: Field) -> Option<&str> {
        match field {
            Field::Name => Some(&self.name),
            Field::Description => Some(&self.description),
            Field::TargetVault => Some(&self.vault_path),
            Field::ListenPort => Some(&self.port),
            Field::AllowHosts => Some(&self.hosts),
            Field::ServerAutostart => None,
        }
    }

    /// As settings, before the rules: only the port's text is read as a number.
    fn parse(&self) -> Result<Instance, Problem> {
        let port = port_value(&self.port).ok_or_else(|| Problem {
            id: Some(self.id.clone()),
            field: Some(Field::ListenPort),
            code: "port_not_number",
        })?;
        Ok(Instance {
            id: self.id.clone(),
            name: self.name.clone(),
            description: (!self.description.is_empty()).then(|| self.description.clone()),
            vault_path: self.vault_path.clone(),
            listen_port: port,
            allow_hosts: host_lines(&self.hosts),
            server_autostart: self.server_autostart,
        })
    }

    /// The fields whose value differs from `saved`'s, compared as values (a port typed as "08765"
    /// is 8765; Host lines left empty are no Host). A field that cannot be read differs.
    fn changed_from(&self, saved: &Instance) -> Vec<Field> {
        let mut fields = Vec::new();
        if self.name != saved.name {
            fields.push(Field::Name);
        }
        if (!self.description.is_empty()).then_some(self.description.as_str())
            != saved.description.as_deref()
        {
            fields.push(Field::Description);
        }
        if self.vault_path != saved.vault_path {
            fields.push(Field::TargetVault);
        }
        if port_value(&self.port) != Some(saved.listen_port) {
            fields.push(Field::ListenPort);
        }
        if host_lines(&self.hosts) != saved.allow_hosts {
            fields.push(Field::AllowHosts);
        }
        if self.server_autostart != saved.server_autostart {
            fields.push(Field::ServerAutostart);
        }
        fields
    }
}

/// The port a text says: ASCII digits only (no sign, no blank; review round 1, S2C4-11), as a
/// number from 0 to 65535 (0 is refused by the rules). Leading zeros are the same number.
fn port_value(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The Host lines of `text`: each line as typed (a trailing CR of a CR LF taken off), the empty
/// ones left out. Nothing else is trimmed: a line with a blank in it is refused by the rules.
pub fn host_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The Host names one per line, as a multi-line edit shows them.
pub fn hosts_text(hosts: &[String]) -> String {
    hosts.join("\r\n")
}

/// Why a draft is not saved: the instance (by its id) and the field, when the rule is about one,
/// and the rule's code (`settings`' own codes, and `port_not_number` for a port that is not one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub id: Option<String>,
    pub field: Option<Field>,
    pub code: &'static str,
}

/// The field a rule of `settings` is about.
fn field_of(code: &str) -> Option<Field> {
    match code {
        "name" | "duplicate_name" => Some(Field::Name),
        "description" => Some(Field::Description),
        "vault_path" => Some(Field::TargetVault),
        "listen_port" | "duplicate_port" => Some(Field::ListenPort),
        "allow_hosts" => Some(Field::AllowHosts),
        _ => None,
    }
}

fn code_of(error: &SettingsError) -> &'static str {
    match error {
        SettingsError::Invalid(code) => code,
        SettingsError::TooLarge => "too_large",
        SettingsError::Legacy => "legacy",
        SettingsError::UnknownVersion(_) => "unknown_version",
        SettingsError::Io => "io",
        SettingsError::WouldOverwrite => "would_overwrite",
    }
}

/// Why an instance was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddRefused {
    /// `settings::MAX_INSTANCES` already.
    Full,
    /// The id is not a new version 4 id (never expected: `new_instance_id`).
    BadId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    basis: Disk,
    instances: Vec<DraftInstance>,
}

impl Draft {
    /// The draft of a file as it was read: every instance as saved.
    pub fn new(basis: Disk) -> Self {
        let instances = basis
            .settings()
            .instances
            .iter()
            .map(DraftInstance::from_saved)
            .collect();
        Self { basis, instances }
    }

    pub fn basis(&self) -> &Disk {
        &self.basis
    }

    /// The saved settings the draft is compared with (the defaults when there was no file).
    pub fn base(&self) -> Settings {
        self.basis.settings()
    }

    pub fn instances(&self) -> &[DraftInstance] {
        &self.instances
    }

    pub fn get(&self, id: &str) -> Option<&DraftInstance> {
        self.instances.iter().find(|instance| instance.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut DraftInstance> {
        self.instances.iter_mut().find(|instance| instance.id == id)
    }

    /// Sets a text field of instance `id`. False when there is no such instance or field, or the
    /// text is the same.
    pub fn set_text(&mut self, id: &str, field: Field, text: &str) -> bool {
        let Some(instance) = self.get_mut(id) else {
            return false;
        };
        let slot = match field {
            Field::Name => &mut instance.name,
            Field::Description => &mut instance.description,
            Field::TargetVault => &mut instance.vault_path,
            Field::ListenPort => &mut instance.port,
            Field::AllowHosts => &mut instance.hosts,
            Field::ServerAutostart => return false,
        };
        if slot == text {
            return false;
        }
        *slot = text.to_owned();
        true
    }

    /// Sets the check box of instance `id`. False when unchanged or there is no such instance.
    pub fn set_autostart(&mut self, id: &str, on: bool) -> bool {
        match self.get_mut(id) {
            Some(instance) if instance.server_autostart != on => {
                instance.server_autostart = on;
                true
            }
            _ => false,
        }
    }

    /// Whether `id` was added in this draft (not saved yet).
    pub fn is_new(&self, id: &str) -> bool {
        self.get(id).is_some() && self.base().instance(id).is_none()
    }

    /// Adds an instance with the id `id` (a new one, `new_instance_id`): a name no other has
    /// (`stem` and a number), no description, no target (it must be chosen), the first port from
    /// `settings::DEFAULT_PORT` up that no instance of the draft names (the settings' own use only:
    /// whether another program uses it is not known here), no Host, not started with the tray.
    /// Nothing is saved, started, made or approved by it.
    pub fn add(&mut self, id: String, stem: &str) -> Result<(), AddRefused> {
        if self.instances.len() >= settings::MAX_INSTANCES {
            return Err(AddRefused::Full);
        }
        if !settings::is_instance_id(&id) || self.taken_id(&id) {
            return Err(AddRefused::BadId);
        }
        let taken_name = |name: &str| {
            self.instances
                .iter()
                .any(|other| other.name.to_lowercase() == name.to_lowercase())
        };
        let name = (1..)
            .map(|n| format!("{stem} {n}"))
            .find(|name| !taken_name(name))
            .unwrap_or_else(|| stem.to_owned());
        let used: Vec<u16> = self
            .instances
            .iter()
            .filter_map(|other| other.port.parse().ok())
            .collect();
        let port = (settings::DEFAULT_PORT..=u16::MAX)
            .find(|port| !used.contains(port))
            .unwrap_or(settings::DEFAULT_PORT);
        self.instances.push(DraftInstance {
            id,
            name,
            description: String::new(),
            vault_path: String::new(),
            port: port.to_string(),
            hosts: String::new(),
            server_autostart: false,
        });
        Ok(())
    }

    /// Whether `id` is in the draft or the saved settings (an id is never given twice).
    pub fn taken_id(&self, id: &str) -> bool {
        self.get(id).is_some() || self.base().instance(id).is_some()
    }

    /// Takes back an instance added in this draft. A saved instance is never removed here (there is
    /// no removal of a saved instance in this dialog): false then.
    pub fn discard_new(&mut self, id: &str) -> bool {
        if !self.is_new(id) {
            return false;
        }
        self.instances.retain(|instance| instance.id != id);
        true
    }

    /// The draft as settings, before the rules: the basis' version and logon start (never edited
    /// here) with the instances as typed.
    pub fn settings(&self) -> Result<Settings, Problem> {
        let base = self.base();
        let instances = self
            .instances
            .iter()
            .map(DraftInstance::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Settings {
            version: base.version,
            autostart: base.autostart,
            instances,
        })
    }

    /// The draft as settings that pass every rule a save applies (`Settings::check`): what a save
    /// writes, or the first rule it breaks, with the instance and field it is about.
    pub fn check(&self) -> Result<Settings, Problem> {
        let settings = self.settings()?;
        settings.check().map_err(|refusal| self.problem(refusal))?;
        Ok(settings)
    }

    fn problem(&self, refusal: Refusal) -> Problem {
        let code = code_of(&refusal.error);
        Problem {
            id: refusal
                .instance
                .and_then(|at| self.instances.get(at))
                .map(|instance| instance.id.clone()),
            field: field_of(code),
            code,
        }
    }

    /// Whether the draft differs from the saved settings, as settings (an edit typed back to what
    /// it was is no change; one that cannot be read is).
    pub fn dirty(&self) -> bool {
        match self.settings() {
            Ok(settings) => settings != self.base(),
            Err(_) => true,
        }
    }

    /// The fields of `id` that differ from what is saved (every field of a new instance).
    pub fn changed(&self, id: &str) -> Vec<Field> {
        let Some(instance) = self.get(id) else {
            return Vec::new();
        };
        match self.base().instance(id) {
            Some(saved) => instance.changed_from(saved),
            None => FIELDS.to_vec(),
        }
    }

    /// A save of this draft took: `basis` (the file as written) is the new basis, and the draft is
    /// that file again (nothing is left "unsaved").
    pub fn rebase(&mut self, basis: Disk) {
        *self = Draft::new(basis);
    }

    /// A save took, but the draft was edited after it was asked for (review round 1, S2C4-08): the
    /// basis moves, and what was typed since is kept (it is compared with the new basis).
    pub fn rebase_keeping_edits(&mut self, basis: Disk) {
        self.basis = basis;
    }
}

/// Why no new instance id was made (review round 1, S2C4-03). Nothing is added then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    /// The system's random source failed: there is no other (never a generator of the tray's own).
    Random,
    /// Every one of `ID_ATTEMPTS` ids was taken (never expected with 122 random bits).
    Taken,
}

/// How many ids are drawn before giving up.
pub const ID_ATTEMPTS: usize = 8;

/// A new instance id: a version 4 UUID in its canonical (lower-case) form, from 16 bytes of the
/// system's random source (`BCryptGenRandom` with the system's preferred generator), none `taken`
/// says is used. Fails closed: a failure of the random source is an error, never a weaker id.
pub fn new_instance_id(taken: impl Fn(&str) -> bool) -> Result<String, IdError> {
    new_instance_id_from(system_random, taken)
}

/// `new_instance_id`, with the random bytes from `random` (false: it failed).
pub fn new_instance_id_from(
    mut random: impl FnMut(&mut [u8; 16]) -> bool,
    taken: impl Fn(&str) -> bool,
) -> Result<String, IdError> {
    for _ in 0..ID_ATTEMPTS {
        let mut bytes = [0u8; 16];
        if !random(&mut bytes) {
            return Err(IdError::Random);
        }
        bytes[6] = (bytes[6] & 0x0F) | 0x40; // version 4
        bytes[8] = (bytes[8] & 0x3F) | 0x80; // RFC 4122 variant (never the nil UUID)
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let id = format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
        if settings::is_instance_id(&id) && !taken(&id) {
            return Ok(id);
        }
    }
    Err(IdError::Taken)
}

/// 16 bytes from the system's preferred random generator. False when it failed.
#[cfg(windows)]
fn system_random(bytes: &mut [u8; 16]) -> bool {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    // SAFETY: the buffer is ours and 16 bytes long; no algorithm handle with this flag.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    status == 0
}

#[cfg(not(windows))]
fn system_random(_bytes: &mut [u8; 16]) -> bool {
    false
}

#[cfg(test)]
mod tests;
