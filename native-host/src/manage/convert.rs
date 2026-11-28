//! Converting the encryption state of the active vault (Issue #51, Slice D): a plain vault becomes a
//! **new** encrypted vault (D1, `encrypt`), an encrypted vault a **new** plain one (D2, `decrypt`).
//! Slice E adds re-issuing the Recovery Spell (`reissue`): an encrypted vault becomes a **new**
//! encrypted vault under a new spell, a new salt and so a new key and vault id
//! (`docs/secure-vault/slice-e.md` §6). The source vault is never written, moved or removed, and
//! the active vault does not change until the user activates the converted one.
//!
//! # Messages
//!
//! - `vault_convert_start {direction, expectedVaultToken, path?, approveWarnings?,
//!   acknowledgePlaintext?}`: the source is the active vault the panel shows (`expectedVaultToken`);
//!   `direction` must fit the active vault (`encrypt` for a plain vault, `decrypt` or `reissue` for
//!   an encrypted one). `decrypt` needs `acknowledgePlaintext: true`: the user confirmed that the new
//!   vault keeps everything unencrypted on disk. Picks the target (a new file; dialog unless
//!   `path`), copies, verifies. D1 and `reissue` answer the new Recovery Spell, once; D2 answers the
//!   converted vault.
//! - `vault_convert_confirm {recoverySpell}` (D1, `reissue`): the spell re-entered in full; with the
//!   new vault's salt it must derive the new vault's key. Then the files get their final names.
//! - `vault_convert_activate {expectedVaultToken}`: the converted vault (its `vaultToken`) becomes
//!   the active vault, publication pending. Under the switch's fence over the old vault the copy is
//!   refreshed from the source first, so no write to the source since the conversion is lost.
//! - `vault_convert_keep {}`: ends the conversion without activating: the converted vault stays, as
//!   a vault that can be opened later (a snapshot of the source at conversion time).
//! - `vault_convert_discard {}`: removes what this conversion created (never the source, never the
//!   active vault).
//!
//! # Transaction
//!
//! The manifest `<app dir>\vault-convert.json` records one conversion at a time; while it exists no
//! other conversion, encrypted creation or restore starts (and no other of those lets a conversion
//! start). The copy is first written to a work file next to the target with an unpredictable name
//! (`.<target name>.<128-bit random hex>.partial`), recorded in the manifest before it is created.
//!
//! | Phase | On disk | Next |
//! |---|---|---|
//! | `converting` | the work file (being written) | discard (then start again) |
//! | `verified` | the work file, verified; D1, reissue: `keys\<newId>.json.pending` | D1, reissue: confirm (spell) or discard; D2: activate / keep (promotes first) or discard |
//! | `converted` | `<target>` (D1, reissue: + `keys\<newId>.json`) | activate, keep or discard |
//! | none | activated (the config names it, publication pending) or kept | — |
//!
//! - Every file is created new (`create_new`) and promoted with `rename_no_replace`.
//! - A request out of order is refused (`vault_convert_incomplete`, `vault_convert_spell_unconfirmed`,
//!   `vault_convert_not_pending`, `vault_convert_invalid_state`).
//! - The new Recovery Spell (D1, reissue) exists only in memory and in the one response of `start`.
//!   The new salt and vault id are recorded in the manifest before anything is written; the key
//!   follows from them and the spell (Slice E), so no `.mckey` is written. A process that dies
//!   before the user confirmed the spell leaves a `verified` conversion that the user confirms (if
//!   the spell was written down) or discards; it is never shown again.
//! - Discarding removes only what is provably this conversion's: the recorded work file, a target
//!   with the recorded file identity, key store entries of the new vault id and salt. Never a file
//!   with the source's identity, never the active vault.
//! - Re-issuing does not revoke the old spell: it still opens the source vault and its backups,
//!   which are kept. Only the new vault needs the new spell.
//! - The source stays in use meanwhile (the copy holds its read lock only while copying).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use super::backup::{checkpoint, crashed, output_failure, Step};
use super::encrypted::{self, key_store_failure, promote_file, requested_spell, GivenKey};
use super::{
    approved, check_location, display, normalize_new, requested_path, require_management, status,
    Failure,
};
use crate::dialog::Dialogs;
use crate::location;
use crate::vault::{
    self, Active, BindingLock, ConfigLock, KeyRequest, KeyStore, NewActive, Session, VaultError,
    WorkKind,
};
use memocampus_native_host::active_vault::VaultMode;
use memocampus_native_host::secure_vault::convert::{self as copy, CopyError, Ends, Keyed};
use memocampus_native_host::secure_vault::recovery::{self, NewVault};
use memocampus_native_host::secure_vault::secret::{CipherSalt, RecoverySpell, VaultId, VaultKey};
use memocampus_native_host::secure_vault::{cipher, fsutil, key_store, spell};
use zeroize::Zeroizing;

pub const MANIFEST: &str = "vault-convert.json";
/// Version 2 (Slice E): the new salt is recorded at start, no sidecar; `reissue`. A version 1
/// manifest is unreadable here and can only be discarded (only the manifest goes).
const MANIFEST_VERSION: u32 = 2;
const WORK_SUFFIX: &str = ".partial";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Encrypt,
    Decrypt,
    /// Slice E: a new spell, so a new encrypted vault.
    Reissue,
}

impl Direction {
    fn code(self) -> &'static str {
        match self {
            Self::Encrypt => "encrypt",
            Self::Decrypt => "decrypt",
            Self::Reissue => "reissue",
        }
    }

    fn source_mode(self) -> VaultMode {
        match self {
            Self::Encrypt => VaultMode::Plain,
            Self::Decrypt | Self::Reissue => VaultMode::Encrypted,
        }
    }

    fn target_mode(self) -> VaultMode {
        match self {
            Self::Decrypt => VaultMode::Plain,
            Self::Encrypt | Self::Reissue => VaultMode::Encrypted,
        }
    }

    /// Whether the target gets a new spell (shown once, confirmed in full).
    fn new_spell(self) -> bool {
        self != Self::Decrypt
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Converting,
    Verified,
    Converted,
}

impl Phase {
    fn code(self) -> &'static str {
        match self {
            Self::Converting => "converting",
            Self::Verified => "verified",
            Self::Converted => "converted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    version: u32,
    direction: Direction,
    /// The source vault, as the config named it, and its file identity when the conversion began.
    source: String,
    source_token: String,
    /// D2, reissue: the source's vault id (its key is this user's key store entry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_vault_id: Option<VaultId>,
    target: String,
    work: String,
    phase: Phase,
    /// D1, reissue: the new vault's salt (generated before anything is written) and the id it names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cipher_salt: Option<CipherSalt>,
    /// The converted file's identity, from verification on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    location_approved: bool,
}

impl Manifest {
    fn target(&self) -> PathBuf {
        PathBuf::from(&self.target)
    }

    fn work(&self) -> PathBuf {
        PathBuf::from(&self.work)
    }

    fn mode(&self) -> VaultMode {
        self.direction.target_mode()
    }

    /// D1, reissue: the new vault's id and salt.
    fn new_ids(&self) -> Option<(VaultId, CipherSalt)> {
        self.vault_id.zip(self.cipher_salt)
    }

    /// What every reader requires: absolute paths, the work file next to the target under a name
    /// of the reserved form, and the ids each direction and phase must (not) have.
    fn consistent(&self) -> bool {
        let target = self.target();
        let work = self.work();
        let work_named = match (target.file_name(), work.file_name()) {
            (Some(target_name), Some(work_name)) => work_name
                .to_string_lossy()
                .strip_prefix(&format!(".{}.", target_name.to_string_lossy()))
                .and_then(|rest| rest.strip_suffix(WORK_SUFFIX))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())),
            _ => false,
        };
        let new_ids = match (self.vault_id, self.cipher_salt) {
            (Some(id), Some(salt)) => id == recovery::vault_id(&salt),
            _ => false,
        };
        let ids = match self.direction {
            Direction::Encrypt => new_ids && self.source_vault_id.is_none(),
            Direction::Decrypt => {
                self.vault_id.is_none()
                    && self.cipher_salt.is_none()
                    && self.source_vault_id.is_some()
            }
            Direction::Reissue => new_ids && self.source_vault_id.is_some(),
        };
        self.version == MANIFEST_VERSION
            && target.is_absolute()
            && Path::new(&self.source).is_absolute()
            && work.parent() == target.parent()
            && work_named
            && ids
            && (self.phase == Phase::Converting || self.token.is_some())
            && memocampus_native_host::active_vault::is_token(&self.source_token)
    }
}

fn app_dir(session: &Session) -> Result<PathBuf, VaultError> {
    session
        .env
        .app_dir
        .clone()
        .ok_or(VaultError::AppDirUnavailable)
}

/// In the profile's own directory (Issue #105): a conversion belongs to the profile that started it.
fn manifest_path(session: &Session) -> Result<PathBuf, VaultError> {
    Ok(session.env.profile_dir()?.join(MANIFEST))
}

fn read_manifest(session: &Session) -> Result<Option<Manifest>, Failure> {
    read_manifest_at(&manifest_path(session)?)
}

/// Issue #105: what the conversion recorded in the profile directory `dir` reserves (its target,
/// its work file, the converted file's identity and its new vault id), unless it is that profile's
/// active vault already. The source is that profile's active vault, held as such. A manifest that
/// cannot be read is an error.
pub(crate) fn claim_at(
    dir: &Path,
    active: Option<&crate::vault::Config>,
) -> Result<Option<vault::Claim>, ()> {
    let manifest = match read_manifest_at(&dir.join(MANIFEST)) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return Ok(None),
        Err(_) => return Err(()),
    };
    if active.is_some_and(|config| proven_completed(&manifest, config)) {
        return Ok(None);
    }
    Ok(Some(vault::Claim {
        paths: vec![manifest.work(), manifest.target()],
        tokens: manifest.token.clone().into_iter().collect(),
        vault_ids: manifest.vault_id.into_iter().collect(),
    }))
}

/// Issue #105 (NEW-1): the conversion became `config`'s active vault, proven by more than its
/// path: the same mode and vault id, and the active file being the very file it verified.
fn proven_completed(manifest: &Manifest, config: &crate::vault::Config) -> bool {
    config.active_vault == manifest.target
        && config.mode == manifest.mode()
        && config.vault_id == manifest.vault_id
        && manifest.token.as_deref().is_some_and(|token| {
            vault::vault_token(&manifest.target()).ok().as_deref() == Some(token)
        })
}

/// Issue #105 (NEW-1): whether the manifest in `dir` records a conversion proven to be `config`'s
/// active vault. Anything unreadable is not proven.
pub(crate) fn completed_at(dir: &Path, config: &crate::vault::Config) -> bool {
    matches!(read_manifest_at(&dir.join(MANIFEST)), Ok(Some(manifest)) if proven_completed(&manifest, config))
}

fn read_manifest_at(path: &Path) -> Result<Option<Manifest>, Failure> {
    match fsutil::read_bounded(path, 16 * 1024) {
        Ok(bytes) => match serde_json::from_slice::<Manifest>(&bytes) {
            Ok(manifest) if manifest.consistent() => Ok(Some(manifest)),
            _ => Err(Failure::with("vault_convert_damaged", json!({}))),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(VaultError::Io.into()),
    }
}

fn write_manifest(session: &Session, manifest: &Manifest, new: bool) -> Result<(), Failure> {
    let bytes = serde_json::to_vec_pretty(manifest).expect("a manifest serializes");
    let path = manifest_path(session)?;
    let written = if new {
        fsutil::publish_new(&path, &bytes)
    } else {
        fsutil::publish_replacing(&path, &bytes)
    };
    written.map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => Failure::with("vault_convert_pending", json!({})),
        _ => VaultError::Io.into(),
    })
}

/// The conversion already became the active vault (a crash before its manifest was removed).
fn completed(session: &Session, manifest: &Manifest) -> bool {
    matches!(vault::resolve(&session.env), Ok(Active::Configured(config))
        if config.active_vault == manifest.target
            && config.mode == manifest.mode()
            && config.vault_id == manifest.vault_id)
}

/// For the status: the conversion the manifest records (not yet activated), or null. An unreadable
/// manifest is reported so that it can be discarded.
pub fn pending_conversion(session: &Session) -> Value {
    match read_manifest(session) {
        Ok(Some(manifest)) if !completed(session, &manifest) => json!({
            "direction": manifest.direction.code(),
            "phase": manifest.phase.code(),
            "path": manifest.target,
            "sourcePath": manifest.source,
            "vaultToken": manifest.token,
        }),
        Ok(_) => Value::Null,
        Err(_) => json!({ "path": null, "phase": "damaged" }),
    }
}

/// Refuses a vault operation that must not run beside an unfinished conversion.
pub fn refuse_while_pending(session: &Session) -> Result<(), Failure> {
    match read_manifest(session) {
        Ok(Some(manifest)) if completed(session, &manifest) => Ok(()),
        Ok(None) => Ok(()),
        Ok(Some(manifest)) => Err(Failure::with(
            "vault_convert_pending",
            json!({ "path": manifest.target }),
        )),
        Err(_) => Err(Failure::with(
            "vault_convert_pending",
            json!({ "path": null }),
        )),
    }
}

/// `vault_open` / `vault_recover` of the pending conversion's target or work file: refused, so
/// that the copy is never used (and written to) before it is activated or kept.
pub fn refuse_converting_file(session: &Session, path: &Path) -> Result<(), Failure> {
    let Ok(Some(manifest)) = read_manifest(session) else {
        return Ok(());
    };
    if completed(session, &manifest) {
        return Ok(());
    }
    let token = vault::vault_token(path).ok();
    let same = |candidate: &Path| {
        candidate == path || (token.is_some() && token == vault::vault_token(candidate).ok())
    };
    if same(&manifest.target()) || same(&manifest.work()) {
        return Err(Failure::with(
            "vault_convert_pending",
            json!({ "path": manifest.target }),
        ));
    }
    Ok(())
}

/// The failure a copy error is reported as. Fixed codes; nothing about the vault's content.
fn copy_failure(error: CopyError) -> Failure {
    match error {
        CopyError::SourceChanged => Failure::with("vault_convert_source_changed", json!({})),
        CopyError::Busy => VaultError::Busy.into(),
        CopyError::DiskFull => Failure::with("disk_full", json!({})),
        CopyError::Keying => VaultError::DecryptFailed.into(),
        CopyError::Mismatch => Failure::with("vault_convert_verify_failed", json!({})),
        CopyError::Io => VaultError::Io.into(),
        CopyError::Db => Failure::with("vault_convert_failed", json!({})),
    }
}

fn random_failure() -> Failure {
    Failure::with("random_unavailable", json!({}))
}

fn step(step: Step) -> Result<(), Failure> {
    checkpoint(step).map_err(|error| output_failure(&error, "vault_convert_failed"))
}

/// The key and salt of the encrypted source (D2, reissue): this Windows user's key store entry for
/// its id and salt.
fn source_key(
    session: &Session,
    path: &Path,
    vault_id: VaultId,
) -> Result<(VaultKey, CipherSalt), Failure> {
    let salt = match cipher::read_head(path) {
        Ok(cipher::Head::Salt(salt)) => salt,
        Ok(_) => return Err(VaultError::ModeMismatch.into()),
        Err(_) => return Err(VaultError::Io.into()),
    };
    let key = session
        .keys()
        .key_for(&KeyRequest {
            vault_id: Some(vault_id),
            salt,
        })
        .map_err(|error| Failure::from(vault::key_kind(error)))?;
    Ok((key, salt))
}

fn default_name(source: &Path, direction: Direction) -> String {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "memocampus".into());
    match direction {
        Direction::Encrypt => format!("{stem}-encrypted.sqlite3"),
        Direction::Decrypt => format!("{stem}-plain.sqlite3"),
        Direction::Reissue => format!("{stem}-new-spell.sqlite3"),
    }
}

/// `vault_convert_start`.
pub fn start(
    session: &mut Session,
    dialogs: &dyn Dialogs,
    message: &Value,
) -> Result<Value, Failure> {
    require_management(session)?;
    let direction = match message.get("direction").and_then(Value::as_str) {
        Some("encrypt") => Direction::Encrypt,
        Some("decrypt") => Direction::Decrypt,
        Some("reissue") => Direction::Reissue,
        _ => return Err(Failure::with("invalid_request", json!({}))),
    };
    let expected = message
        .get("expectedVaultToken")
        .and_then(Value::as_str)
        .filter(|token| crate::image_original::is_hex64(token))
        .ok_or_else(|| Failure::with("invalid_vault_token", json!({})))?
        .to_owned();
    if direction == Direction::Decrypt
        && message.get("acknowledgePlaintext").and_then(Value::as_bool) != Some(true)
    {
        return Err(Failure::with(
            "vault_convert_plaintext_unacknowledged",
            json!({}),
        ));
    }
    // One vault operation of this kind at a time.
    if let Some(manifest) = read_manifest(session)? {
        if !completed(session, &manifest) {
            return Err(Failure::with(
                "vault_convert_pending",
                json!({ "path": manifest.target }),
            ));
        }
        let _ = fs::remove_file(manifest_path(session)?);
    }
    if let Some(path) = encrypted::pending_creation(session) {
        return Err(Failure::with(
            "vault_creation_pending",
            json!({ "path": path }),
        ));
    }
    if !super::restore::pending_restore(session).is_null() {
        return Err(Failure::with("vault_restore_pending", json!({})));
    }
    // The source: the active vault the panel shows, opened (a hot journal is rolled back here).
    let ticket = session.ticket()?;
    let active = session.active_target()?;
    if ticket.token != expected || active.path != ticket.path {
        return Err(VaultError::Switched.into());
    }
    if active.mode != direction.source_mode() {
        return Err(Failure::with(
            "vault_convert_mode_mismatch",
            json!({ "mode": active.mode.code() }),
        ));
    }
    let source = PathBuf::from(&ticket.path);
    let source_vault_id = match direction {
        Direction::Encrypt => None,
        Direction::Decrypt | Direction::Reissue => {
            Some(active.vault_id.ok_or(VaultError::ConfigInvalid)?)
        }
    };
    // D1, reissue: the new spell and salt, before anything is written. A re-issue never keeps the
    // source's salt (nor, with it, its key or vault id).
    let made = if direction.new_spell() {
        let avoid = match cipher::read_head(Path::new(&ticket.path)) {
            Ok(cipher::Head::Salt(salt)) => Some(salt),
            _ => None,
        };
        let spell = RecoverySpell::generate().map_err(|_| random_failure())?;
        let salt = recovery::fresh_salt(avoid.as_ref()).map_err(|_| random_failure())?;
        Some(NewVault::of(spell, salt))
    } else {
        None
    };
    // Neither a connection nor a lock is held while the dialog is open.
    session.reset();
    let target = match requested_path(message, "path")? {
        Some(path) => path,
        None => dialogs
            .choose_convert_target(
                source.parent().unwrap_or(Path::new("")),
                &default_name(&source, direction),
                direction.target_mode() == VaultMode::Encrypted,
            )
            .ok_or(VaultError::Cancelled)?,
    };
    let target = normalize_new(&target)?;
    if target.exists() {
        // However its path is spelled (an 8.3 alias, another case), the source itself.
        if vault::vault_token(&target).ok().as_deref() == Some(ticket.token.as_str()) {
            return Err(Failure::with(
                "vault_convert_same_as_source",
                json!({ "path": display(&target) }),
            ));
        }
        return Err(Failure::with(
            "file_exists",
            json!({ "path": display(&target) }),
        ));
    }
    let mut reserved = Vec::new();
    for suffix in ["-journal", "-wal", "-shm"] {
        reserved.push(fsutil::with_suffix(&target, suffix));
    }
    if let Some(taken) = reserved.iter().find(|path| path.exists()) {
        return Err(Failure::with(
            "file_exists",
            json!({ "path": display(taken) }),
        ));
    }
    let assessment = location::probe(&target, session.env.exe_dir.as_deref());
    let location_approved = check_location(&assessment, &target, approved(message))?;
    let name = target
        .file_name()
        .ok_or(VaultError::InvalidPath)?
        .to_string_lossy()
        .into_owned();
    let work = target.with_file_name(format!(
        ".{name}.{}{WORK_SUFFIX}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        direction,
        source: ticket.path.clone(),
        source_token: ticket.token.clone(),
        source_vault_id,
        target: display(&target),
        work: display(&work),
        phase: Phase::Converting,
        vault_id: made.as_ref().map(|made| made.id),
        cipher_salt: made.as_ref().map(|made| made.salt),
        token: None,
        location_approved,
    };
    fs::create_dir_all(session.env.profile_dir()?).map_err(|_| VaultError::Io)?;
    // Issue #105: the target and the work file are reserved (the manifest) only if no profile holds
    // them, checked and reserved under one binding lock; the copy itself runs outside it.
    {
        let binding = BindingLock::acquire(&session.env)?;
        for path in [&target, &work] {
            vault::ensure_claimable(&session.env, &binding, path, manifest.vault_id, None)?;
        }
        write_manifest(session, &manifest, true)?;
    }
    let outcome = match made {
        Some(made) => encrypt(session, &mut manifest, made),
        None => decrypt(session, &mut manifest),
    };
    match outcome {
        Ok(mut answer) => {
            session.reset();
            answer["path"] = display(&target).into();
            answer["sourcePath"] = ticket.path.into();
            answer["direction"] = direction.code().into();
            answer["phase"] = manifest.phase.code().into();
            answer["vaultToken"] = json!(manifest.token);
            answer["status"] = status(session);
            Ok(answer)
        }
        Err(mut failure) => {
            if !crashed() {
                let _ = remove_converted(session, &manifest);
            }
            failure.extra.insert("path".into(), display(&target).into());
            Err(failure)
        }
    }
}

/// The empty work file, created new under the name the manifest recorded.
fn create_work(manifest: &Manifest) -> Result<(), Failure> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(manifest.work())
        .map(drop)
        .map_err(|error| output_failure(&error, "vault_convert_failed"))
}

/// Counts of a verified copy, for the user to compare with the source.
fn counts_of(path: &Path, mode: VaultMode, key: Option<&VaultKey>) -> Value {
    let keys: Box<dyn vault::KeySource> = match key {
        Some(key) => Box::new(GivenKey(key.duplicate())),
        None => Box::new(vault::NoKeys),
    };
    let vault_id = key.map(|_| VaultId::from_array([0; 16]));
    vault::open_vault_in(path, mode, vault_id, keys.as_ref())
        .ok()
        .and_then(|db| vault::content_counts(&db).ok())
        .map_or(Value::Null, |(counts, images, _)| {
            json!({ "visits": counts.visits, "snapshots": counts.snapshots, "images": images.1, "pages": counts.pages, "pageBlobs": counts.page_blobs })
        })
}

/// D1 (plain source) and reissue (encrypted source, keyed with this user's key): copy into the work
/// file keyed with the new key and salt, verify, protect the new key with DPAPI; answers the new
/// spell, once.
fn encrypt(session: &Session, manifest: &mut Manifest, made: NewVault) -> Result<Value, Failure> {
    let (vault_id, salt) = manifest.new_ids().ok_or(VaultError::ConfigInvalid)?;
    if vault_id != made.id || salt != made.salt {
        return Err(Failure::with("vault_convert_damaged", json!({})));
    }
    let source = PathBuf::from(&manifest.source);
    let source_key = match manifest.direction {
        Direction::Reissue => {
            let id = manifest.source_vault_id.ok_or(VaultError::ConfigInvalid)?;
            Some(source_key(session, &source, id)?.0)
        }
        _ => None,
    };
    let target_key = Keyed {
        key: &made.key,
        salt: &made.salt,
    };
    let work = manifest.work();
    create_work(manifest)?;
    step(Step::ConvertCopy)?;
    copy::export(&Ends {
        source: &source,
        source_key: source_key.as_ref(),
        source_token: &manifest.source_token,
        target: &work,
        target_key: Some(target_key),
    })
    .map_err(copy_failure)?;
    drop(source_key);
    step(Step::ConvertVerify)?;
    copy::verify(&work, Some(target_key)).map_err(copy_failure)?;
    step(Step::ConvertKeys)?;
    let app = app_dir(session)?;
    key_store::store(&app, &vault_id, &salt, &made.key, key_store::Write::Pending)
        .map_err(key_store_failure)?;
    verify_keys(session, manifest, &made.spell)?;
    let counts = counts_of(&work, VaultMode::Encrypted, Some(&made.key));
    manifest.token = Some(vault::vault_token(&work)?);
    manifest.phase = Phase::Verified;
    write_manifest(session, manifest, false)?;
    // The only time this spell leaves the host: in this response to the panel, nowhere else.
    let shown: Zeroizing<String> = spell::encode(&made.spell);
    drop(made);
    Ok(json!({ "recoverySpell": shown.as_str(), "counts": counts }))
}

/// D2: copy the encrypted source (keyed with this user's key) into the plain work file, verify,
/// promote it to the target name.
fn decrypt(session: &Session, manifest: &mut Manifest) -> Result<Value, Failure> {
    let vault_id = manifest.source_vault_id.ok_or(VaultError::ConfigInvalid)?;
    let source = PathBuf::from(&manifest.source);
    let (key, _) = source_key(session, &source, vault_id)?;
    let work = manifest.work();
    create_work(manifest)?;
    step(Step::ConvertCopy)?;
    copy::export(&Ends {
        source: &source,
        source_key: Some(&key),
        source_token: &manifest.source_token,
        target: &work,
        target_key: None,
    })
    .map_err(copy_failure)?;
    drop(key);
    step(Step::ConvertVerify)?;
    copy::verify(&work, None).map_err(copy_failure)?;
    let counts = counts_of(&work, VaultMode::Plain, None);
    manifest.token = Some(vault::vault_token(&work)?);
    manifest.phase = Phase::Verified;
    write_manifest(session, manifest, false)?;
    promote(session, manifest)?;
    Ok(json!({ "counts": counts }))
}

/// D1, reissue: the DPAPI entry and the converted database open to the key `secret` derives with
/// the new salt. Each file under its pending name, or under its final name once promoted.
fn verify_keys(
    session: &Session,
    manifest: &Manifest,
    secret: &RecoverySpell,
) -> Result<VaultKey, Failure> {
    let damaged = || Failure::with("vault_convert_damaged", json!({}));
    let Some((vault_id, salt)) = manifest.new_ids() else {
        return Err(damaged());
    };
    let target = manifest.target();
    let app = app_dir(session)?;
    let pick = |pending: PathBuf, promoted: PathBuf| {
        if pending.exists() {
            pending
        } else {
            promoted
        }
    };
    let stored = key_store::unlock_pending(&app, &vault_id, &salt)
        .or_else(|_| key_store::unlock(&app, &vault_id, &salt))
        .map_err(|_| damaged())?;
    if !recovery::vault_key(secret, &salt).same_as(&stored) {
        return Err(Failure::with("recovery_spell_rejected", json!({})));
    }
    let db_path = pick(manifest.work(), target);
    if cipher::read_head(&db_path).ok() != Some(cipher::Head::Salt(salt)) {
        return Err(damaged());
    }
    vault::open_checked_in(
        &db_path,
        VaultMode::Encrypted,
        Some(vault_id),
        &GivenKey(stored.duplicate()),
    )
    .map_err(|_| damaged())?;
    Ok(stored)
}

/// Moves the verified files to their final names (no replacement), idempotently.
fn promote(session: &Session, manifest: &mut Manifest) -> Result<(), Failure> {
    step(Step::ConvertPromote)?;
    let target = manifest.target();
    let token = manifest.token.clone().ok_or(VaultError::Io)?;
    let promoted = (|| -> io::Result<()> {
        if let Some((vault_id, salt)) = manifest.new_ids() {
            let app = app_dir(session).map_err(|_| io::Error::other("app dir"))?;
            key_store::promote_pending(&app, &vault_id, &salt)?;
        }
        promote_file(&manifest.work(), &target, |path| {
            vault::vault_token(path).ok().as_deref() == Some(token.as_str())
        })
    })();
    promoted.map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => {
            Failure::with("file_exists", json!({ "path": display(&target) }))
        }
        _ => VaultError::Io.into(),
    })?;
    manifest.phase = Phase::Converted;
    write_manifest(session, manifest, false)
}

/// `vault_convert_confirm` (D1, reissue): the new spell, re-entered in full.
pub fn confirm(session: &mut Session, message: &Value) -> Result<Value, Failure> {
    require_management(session)?;
    let secret = requested_spell(message)?;
    let _lock = ConfigLock::acquire(&session.env)?;
    let mut manifest = match read_manifest(session)? {
        Some(manifest) if !completed(session, &manifest) => manifest,
        _ => return Err(Failure::with("vault_convert_not_pending", json!({}))),
    };
    if !manifest.direction.new_spell() {
        return Err(Failure::with("vault_convert_invalid_state", json!({})));
    }
    if manifest.phase == Phase::Converting {
        return Err(Failure::with(
            "vault_convert_incomplete",
            json!({ "path": manifest.target }),
        ));
    }
    // A wrong spell leaves everything as it was: the user may try again.
    verify_keys(session, &manifest, &secret)?;
    drop(secret);
    if manifest.phase == Phase::Verified {
        promote(session, &mut manifest)?;
    }
    session.reset();
    Ok(json!({
        "path": manifest.target,
        "vaultToken": manifest.token,
        "phase": manifest.phase.code(),
        "status": status(session),
    }))
}

/// The manifest of a conversion that may be activated or kept: converted (D2 verified: promoted
/// now). Out-of-order requests are refused.
fn ready(session: &Session, manifest: &mut Manifest) -> Result<(), Failure> {
    match (manifest.direction, manifest.phase) {
        (_, Phase::Converting) => Err(Failure::with(
            "vault_convert_incomplete",
            json!({ "path": manifest.target }),
        )),
        (Direction::Encrypt | Direction::Reissue, Phase::Verified) => Err(Failure::with(
            "vault_convert_spell_unconfirmed",
            json!({ "path": manifest.target }),
        )),
        (Direction::Decrypt, Phase::Verified) => promote(session, manifest),
        (_, Phase::Converted) => Ok(()),
    }
}

/// `vault_convert_activate`: the converted vault becomes the active vault, publication pending.
pub fn activate(session: &mut Session, message: &Value) -> Result<Value, Failure> {
    require_management(session)?;
    let expected = message
        .get("expectedVaultToken")
        .and_then(Value::as_str)
        .filter(|token| crate::image_original::is_hex64(token))
        .ok_or_else(|| Failure::with("invalid_vault_token", json!({})))?
        .to_owned();
    let lock = ConfigLock::acquire(&session.env)?;
    let mut manifest = match read_manifest(session)? {
        Some(manifest) => manifest,
        None => return Err(Failure::with("vault_convert_not_pending", json!({}))),
    };
    let target = manifest.target();
    if completed(session, &manifest) {
        let _ = fs::remove_file(manifest_path(session)?);
        session.reset();
        return Ok(json!({ "path": display(&target), "status": status(session) }));
    }
    if manifest.token.as_deref() != Some(expected.as_str()) && manifest.phase != Phase::Converting {
        return Err(VaultError::Switched.into());
    }
    ready(session, &mut manifest)?;
    if vault::vault_token(&target).ok() != manifest.token {
        return Err(Failure::with(
            "vault_convert_damaged",
            json!({ "path": display(&target) }),
        ));
    }
    let source = PathBuf::from(&manifest.source);
    let app = app_dir(session)?;
    // The keys of both ends: the new vault's (D1, reissue: its promoted key store entry, with its
    // salt) and the source's (D2, reissue: this user's entry).
    let target_key = match manifest.new_ids() {
        Some((vault_id, salt)) => Some((
            key_store::unlock(&app, &vault_id, &salt)
                .map_err(|_| Failure::from(VaultError::KeyUnavailable))?,
            salt,
        )),
        None => None,
    };
    let source_key = match manifest.direction {
        Direction::Encrypt => None,
        Direction::Decrypt | Direction::Reissue => {
            let vault_id = manifest.source_vault_id.ok_or(VaultError::ConfigInvalid)?;
            Some(source_key(session, &source, vault_id)?.0)
        }
    };
    let target_keyed = target_key.as_ref().map(|(key, salt)| Keyed { key, salt });
    let new = match (manifest.direction.target_mode(), manifest.vault_id) {
        (VaultMode::Encrypted, Some(vault_id)) => NewActive::encrypted(&target, vault_id),
        (VaultMode::Plain, None) => NewActive::plain(&target),
        _ => return Err(Failure::with("vault_convert_damaged", json!({}))),
    };
    let keys = KeyStore::of(&session.env);
    vault::open_checked_in(&target, new.mode, new.vault_id, &keys).map_err(|failure| {
        Failure::with(failure.kind.code(), json!({ "path": display(&target) }))
    })?;
    let mut refreshed: Option<Failure> = None;
    // Issue #105: the activation completes this conversion, so it may take what it reserved.
    let switched = vault::switch_completing(
        &session.env,
        &lock,
        &new,
        manifest.location_approved,
        &keys,
        true,
        WorkKind::Convert,
        &mut || {
            // Writers of the old active vault (normally the source) are fenced off: the copy is
            // brought up to date with every write the source took since the conversion.
            let result = step(Step::ConvertRefresh)
                .and_then(|()| {
                    copy::refresh(&Ends {
                        source: &source,
                        source_key: source_key.as_ref(),
                        source_token: &manifest.source_token,
                        target: &target,
                        target_key: target_keyed,
                    })
                    .map_err(copy_failure)
                })
                .and_then(|()| copy::verify(&target, target_keyed).map_err(copy_failure));
            result.map_err(|failure| {
                refreshed = Some(failure);
                VaultError::Io
            })
        },
    );
    if let Err(error) = switched {
        let mut failure = refreshed.unwrap_or_else(|| error.into());
        failure.extra.insert("path".into(), display(&target).into());
        return Err(failure);
    }
    let _ = fs::remove_file(manifest_path(session)?);
    drop(lock);
    session.reset();
    Ok(json!({ "path": display(&target), "status": status(session) }))
}

/// `vault_convert_keep`: the conversion ends without activation; the converted vault stays.
pub fn keep(session: &mut Session) -> Result<Value, Failure> {
    require_management(session)?;
    let _lock = ConfigLock::acquire(&session.env)?;
    let mut manifest = match read_manifest(session)? {
        Some(manifest) if !completed(session, &manifest) => manifest,
        _ => return Err(Failure::with("vault_convert_not_pending", json!({}))),
    };
    ready(session, &mut manifest)?;
    let _ = fs::remove_file(manifest_path(session)?);
    session.reset();
    Ok(json!({ "path": manifest.target, "status": status(session) }))
}

/// Removes what the recorded conversion provably created, and the manifest. Never the source,
/// never the active vault.
///
/// Issue #105: never anything any profile holds either (an active vault by path or identity, a key
/// an active vault or another profile's work uses, a file another profile reserved). Checked and
/// removed under one binding lock; if it cannot be taken, nothing is removed and the manifest
/// stays (`vault_busy`).
fn remove_converted(session: &Session, manifest: &Manifest) -> Result<(), VaultError> {
    let binding = BindingLock::acquire(&session.env)?;
    let env = &session.env;
    let target = manifest.target();
    let work = manifest.work();
    let active =
        |path: &Path| !vault::removable(env, &binding, Some(path), None, WorkKind::Convert);
    let source = |path: &Path| {
        path == Path::new(&manifest.source)
            || vault::vault_token(path).ok().as_deref() == Some(manifest.source_token.as_str())
    };
    let ours = |path: &Path| match &manifest.token {
        Some(token) => vault::vault_token(path).ok().as_deref() == Some(token.as_str()),
        // Before verification only the work file this conversion created (`create_new`, under the
        // unpredictable name it recorded first) can be its own.
        None => path == work,
    };
    for db in [work.clone(), target.clone()] {
        if active(&db) || source(&db) {
            continue;
        }
        let removable = db.exists() && ours(&db);
        if removable {
            let _ = fs::remove_file(&db);
        }
        if removable || (db == work && !db.exists()) {
            let _ = fs::remove_file(fsutil::with_suffix(&db, "-journal"));
        }
    }
    if let Some((vault_id, salt)) = manifest.new_ids() {
        if let Some(app) = env.app_dir.as_deref() {
            if vault::removable(env, &binding, None, Some(vault_id), WorkKind::Convert) {
                key_store::remove_created(app, &vault_id, Some(&salt));
            }
        }
    }
    if let Ok(path) = manifest_path(session) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

/// `vault_convert_discard`.
pub fn discard(session: &mut Session) -> Result<Value, Failure> {
    require_management(session)?;
    let _lock = ConfigLock::acquire(&session.env)?;
    match read_manifest(session) {
        Ok(Some(manifest)) if !completed(session, &manifest) => {
            remove_converted(session, &manifest)?
        }
        // Activated already, nothing recorded, or a manifest this version cannot read (it names
        // nothing that could safely be removed): only the manifest goes.
        _ => {
            let _ = fs::remove_file(manifest_path(session)?);
        }
    }
    session.reset();
    Ok(json!({ "status": status(session) }))
}
