//! Backups of everything a server is made of, and the way back to one.
//!
//! A backup is one JSON file with the configuration, the saved state and the
//! accounts. Backups live in `backups/` next to the configuration.
//!
//! A running server would overwrite restored files with what it has in memory.
//! Restoring is therefore only requested here, and happens at the next start:
//!
//! 1. [`BackupStore::request_restore`] writes `restore-request.json`.
//! 2. [`BackupStore::begin_start`] keeps the current files in
//!    `restore-undo.json` and replaces them.
//! 3. [`BackupStore::confirm_start`] removes `restore-undo.json` once the
//!    server is up. If the server fails instead, or finds the file at the next
//!    start because it never came that far, the previous files come back.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sonium_common::config::ServerConfig;
use tracing::{info, warn};

use crate::auth::{replace_file, UserStore};
use crate::persistence::{PersistedClient, SavedState, StateFile, STATE_FILE};

const USERS_FILE: &str = "users.json";
const DIRECTORY: &str = "backups";
const PREFIX: &str = "sonium-backup-";
const REQUEST_FILE: &str = "restore-request.json";
const UNDO_FILE: &str = "restore-undo.json";
const RESULT_FILE: &str = "restore-result.json";

const FORMAT: &str = "sonium-backup";
const VERSION: u32 = 1;
const KEEP_DAILY: usize = 14;
/// Of those made before a change of the configuration or a restore.
const KEEP_BEFORE: usize = 10;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("no such backup")]
    NotFound,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

type Result<T> = std::result::Result<T, BackupError>;

fn invalid(what: impl std::fmt::Display) -> BackupError {
    BackupError::Invalid(what.to_string())
}

/// Why a backup was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Daily,
    Manual,
    BeforeChange,
    BeforeRestore,
    Imported,
}

impl Reason {
    fn slug(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Manual => "manual",
            Self::BeforeChange => "before-change",
            Self::BeforeRestore => "before-restore",
            Self::Imported => "imported",
        }
    }

    /// How many to keep, together with which others.
    fn retention(self) -> Option<(usize, &'static [Reason])> {
        match self {
            Self::Daily => Some((KEEP_DAILY, &[Self::Daily])),
            Self::BeforeChange | Self::BeforeRestore => {
                Some((KEEP_BEFORE, &[Self::BeforeChange, Self::BeforeRestore]))
            }
            Self::Manual | Self::Imported => None,
        }
    }
}

/// What can be restored on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// `sonium.toml`
    Config,
    /// Zones, and name, volume, latency and zone of every speaker.
    Zones,
    /// Processing of the speakers, presets and EQ of the sources.
    Sound,
    /// Accounts and their passwords.
    Users,
}

impl Part {
    pub const ALL: [Part; 4] = [Part::Config, Part::Zones, Part::Sound, Part::Users];
}

/// The file itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Backup {
    format: String,
    version: u32,
    created_at: DateTime<Utc>,
    reason: Reason,
    sonium_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    config: Option<String>,
    /// As it was on disk, so that nothing this version cannot read gets lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<Value>,
    /// Without the secret that signs sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    users: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupInfo {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub reason: Reason,
    pub sonium_version: String,
    pub size: u64,
    pub parts: Vec<Part>,
    pub zones: Option<usize>,
    pub speakers: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
}

/// One difference between now and after restoring.
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub kind: ChangeKind,
    /// `setting`, `source`, `zone`, `speaker`, `source_eq`, `preset` or `user`.
    pub what: &'static str,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Which properties of a speaker, zone or user change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<&'static str>,
}

impl Change {
    fn new(kind: ChangeKind, what: &'static str, name: impl Into<String>) -> Self {
        Self {
            kind,
            what,
            name: name.into(),
            from: None,
            to: None,
            fields: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PartPreview {
    pub part: Part,
    /// Also true if only comments of the configuration differ.
    pub changed: bool,
    pub changes: Vec<Change>,
    /// Why this part cannot be restored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Request {
    id: String,
    parts: Vec<Part>,
    backup: Backup,
}

/// The files as they were, to be written back if the server does not start.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Undo {
    backup_created_at: DateTime<Utc>,
    parts: Vec<Part>,
    config: Option<String>,
    state: Option<String>,
    users: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Restored,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastRestore {
    pub at: DateTime<Utc>,
    pub outcome: Outcome,
    pub backup_created_at: DateTime<Utc>,
    pub parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingRestore {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreStatus {
    pub pending: Option<PendingRestore>,
    pub last: Option<LastRestore>,
}

/// What a start of the server found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Normal,
    /// The files of a backup are in place. Confirm the start, or roll back.
    Trial,
    /// The last start never confirmed them, so the previous files are back.
    RolledBack,
}

/// Every method reads and writes files and may block for as long as the disk
/// takes: call them from a blocking thread while audio is playing.
pub struct BackupStore {
    config_path: PathBuf,
    directory: PathBuf,
    lock: Mutex<()>,
}

impl BackupStore {
    pub fn new(config_path: &Path) -> Self {
        let directory = match config_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        Self {
            config_path: config_path.to_path_buf(),
            directory,
            lock: Mutex::new(()),
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// Where the configuration, the saved state and the backups are.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    // ── Making and managing backups ───────────────────────────────────────

    pub fn create(&self, reason: Reason) -> Result<BackupInfo> {
        let _lock = self.lock.lock();
        self.create_at(reason, Utc::now())
    }

    /// Make the backup of the day, unless there is one of the last 24 hours.
    pub fn create_daily(&self, now: DateTime<Utc>) -> Result<Option<BackupInfo>> {
        let _lock = self.lock.lock();
        let recent = |b: &BackupInfo| {
            b.reason == Reason::Daily
                && b.created_at <= now
                && b.created_at > now - Duration::hours(24)
        };
        if self.list().iter().any(recent) {
            return Ok(None);
        }
        self.create_at(Reason::Daily, now).map(Some)
    }

    fn create_at(&self, reason: Reason, now: DateTime<Utc>) -> Result<BackupInfo> {
        let json = |name: &str| -> Result<Option<Value>> {
            let Some(text) = read_if_exists(&self.directory.join(name))? else {
                return Ok(None);
            };
            match serde_json::from_str(&text) {
                Ok(value) => Ok(Some(value)),
                Err(error) => {
                    warn!(file = name, %error, "Unreadable file left out of the backup");
                    Ok(None)
                }
            }
        };
        let mut users = json(USERS_FILE)?;
        if let Some(Value::Object(users)) = &mut users {
            users.remove("jwt_secret");
        }
        self.add(&Backup {
            format: FORMAT.into(),
            version: VERSION,
            created_at: now,
            reason,
            sonium_version: env!("CARGO_PKG_VERSION").into(),
            config: read_if_exists(&self.config_path)?,
            state: json(STATE_FILE)?,
            users,
        })
    }

    fn add(&self, backup: &Backup) -> Result<BackupInfo> {
        let directory = self.directory.join(DIRECTORY);
        std::fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        }

        // An imported backup keeps its date, but not its place in the directory.
        let mut stamp = match backup.reason {
            Reason::Imported => Utc::now(),
            _ => backup.created_at,
        };
        let (id, path) = loop {
            let id = format!(
                "{}-{}",
                stamp.format("%Y%m%dT%H%M%S%3fZ"),
                backup.reason.slug()
            );
            let path = self.path_of(&id);
            if !path.exists() {
                break (id, path);
            }
            stamp += Duration::milliseconds(1);
        };
        let json = serde_json::to_vec_pretty(backup).map_err(std::io::Error::other)?;
        write_private(&path, &json)?;
        info!(backup = %id, "Backup created");
        self.prune(backup.reason, &id);
        Ok(backup.info(id, json.len() as u64))
    }

    fn prune(&self, reason: Reason, newest: &str) {
        let Some((keep, group)) = reason.retention() else {
            return;
        };
        let surplus = self
            .list()
            .into_iter()
            .filter(|b| group.contains(&b.reason) && b.id != newest)
            .skip(keep - 1);
        for backup in surplus {
            if let Err(error) = std::fs::remove_file(self.path_of(&backup.id)) {
                warn!(backup = %backup.id, %error, "Could not remove an old backup");
            }
        }
    }

    /// All backups, newest first.
    pub fn list(&self) -> Vec<BackupInfo> {
        let Ok(entries) = std::fs::read_dir(self.directory.join(DIRECTORY)) else {
            return vec![];
        };
        let mut backups: Vec<BackupInfo> = entries
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                let id = name.strip_prefix(PREFIX)?.strip_suffix(".json")?;
                match self.load(id) {
                    Ok((backup, size)) => Some(backup.info(id.to_owned(), size)),
                    Err(error) => {
                        warn!(backup = id, %error, "Ignoring an unreadable backup");
                        None
                    }
                }
            })
            .collect();
        backups.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
        backups
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let _lock = self.lock.lock();
        let path = self.existing(id)?;
        Ok(std::fs::remove_file(path)?)
    }

    /// The file to download. Without the accounts it holds no password hashes,
    /// but still the configuration, which may contain keys of the sources.
    pub fn export(&self, id: &str, with_users: bool) -> Result<Vec<u8>> {
        let (mut backup, _) = self.load(id)?;
        if !with_users {
            backup.users = None;
        }
        Ok(serde_json::to_vec_pretty(&backup).map_err(std::io::Error::other)?)
    }

    /// Add a file that was downloaded before, maybe from another server.
    pub fn import(&self, bytes: &[u8]) -> Result<BackupInfo> {
        let mut backup = Backup::parse(bytes)?;
        for part in backup.parts() {
            backup.check(part)?;
        }
        if backup.parts().is_empty() {
            return Err(invalid("the backup is empty"));
        }
        if let Some(Value::Object(users)) = &mut backup.users {
            users.remove("jwt_secret");
        }
        backup.reason = Reason::Imported;
        let _lock = self.lock.lock();
        self.add(&backup)
    }

    fn path_of(&self, id: &str) -> PathBuf {
        self.directory
            .join(DIRECTORY)
            .join(format!("{PREFIX}{id}.json"))
    }

    fn existing(&self, id: &str) -> Result<PathBuf> {
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if id.is_empty() || !id.chars().all(valid) {
            return Err(BackupError::NotFound);
        }
        let path = self.path_of(id);
        path.is_file().then_some(path).ok_or(BackupError::NotFound)
    }

    fn load(&self, id: &str) -> Result<(Backup, u64)> {
        let bytes = std::fs::read(self.existing(id)?)?;
        Ok((Backup::parse(&bytes)?, bytes.len() as u64))
    }

    // ── The configuration ─────────────────────────────────────────────────

    /// Replace the configuration, and keep a backup of everything before.
    pub fn write_config(&self, text: &str) -> Result<()> {
        let _lock = self.lock.lock();
        match read_if_exists(&self.config_path) {
            Ok(Some(old)) if old == text => return Ok(()),
            Ok(None) => {}
            _ => {
                // Without a backup it must still be possible to repair the configuration.
                if let Err(error) = self.create_at(Reason::BeforeChange, Utc::now()) {
                    warn!(%error, "No backup before changing the configuration");
                }
            }
        }
        Ok(write_config_file(&self.config_path, text.as_bytes())?)
    }

    // ── Restoring ─────────────────────────────────────────────────────────

    /// What restoring each part would change.
    pub fn preview(&self, id: &str) -> Result<Vec<PartPreview>> {
        let (backup, _) = self.load(id)?;
        let now = self.current()?;
        Ok(backup
            .parts()
            .into_iter()
            .map(|part| {
                let changes = backup.check(part).and_then(|()| backup.changes(part, &now));
                let error = changes.as_ref().err().map(ToString::to_string);
                let changes = changes.unwrap_or_default();
                PartPreview {
                    part,
                    changed: !changes.is_empty()
                        || part == Part::Config && backup.config != now.config,
                    changes,
                    error,
                }
            })
            .collect())
    }

    /// Restore these parts at the next start of the server.
    pub fn request_restore(&self, id: &str, parts: &[Part]) -> Result<()> {
        let (backup, _) = self.load(id)?;
        if parts.is_empty() {
            return Err(invalid("choose what to restore"));
        }
        let available = backup.parts();
        for part in parts {
            if !available.contains(part) {
                return Err(invalid("the backup does not contain everything you chose"));
            }
            backup.check(*part)?;
        }
        if parts.contains(&Part::Config) && self.config_path.exists() {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&self.config_path)
                .map_err(|e| invalid(format!("the configuration cannot be written: {e}")))?;
        }
        let request = Request {
            id: id.to_owned(),
            parts: Part::ALL
                .into_iter()
                .filter(|p| parts.contains(p))
                .collect(),
            backup,
        };
        let _lock = self.lock.lock();
        self.write_json(REQUEST_FILE, &request)
    }

    pub fn cancel_restore(&self) -> Result<()> {
        let _lock = self.lock.lock();
        Ok(remove_if_exists(&self.directory.join(REQUEST_FILE))?)
    }

    pub fn restore_status(&self) -> RestoreStatus {
        RestoreStatus {
            pending: self
                .read_json::<Request>(REQUEST_FILE)
                .map(|request| PendingRestore {
                    id: request.id,
                    created_at: request.backup.created_at,
                    parts: request.parts,
                }),
            last: self.read_json(RESULT_FILE),
        }
    }

    /// Call before reading any of the files.
    pub fn begin_start(&self) -> Start {
        let _lock = self.lock.lock();
        if self.directory.join(UNDO_FILE).exists() {
            self.undo("the server did not finish starting with the backup");
            return Start::RolledBack;
        }
        if !self.directory.join(REQUEST_FILE).exists() {
            return Start::Normal;
        }
        let Some(request) = self.read_json::<Request>(REQUEST_FILE) else {
            warn!("Ignoring an unreadable request to restore a backup");
            let _ = remove_if_exists(&self.directory.join(REQUEST_FILE));
            return Start::Normal;
        };
        match self.apply(&request) {
            Ok(()) => Start::Trial,
            Err(error) => {
                self.undo(&error.to_string());
                Start::RolledBack
            }
        }
    }

    fn apply(&self, request: &Request) -> Result<()> {
        if let Err(error) = self.create_at(Reason::BeforeRestore, Utc::now()) {
            warn!(%error, "No backup before restoring");
        }
        let now = self.current()?;
        self.write_json(
            UNDO_FILE,
            &Undo {
                backup_created_at: request.backup.created_at,
                parts: request.parts.clone(),
                config: now.config.clone(),
                state: now.state.clone(),
                users: now.users.clone(),
            },
        )?;
        // From here on the undo file decides. A request that stayed would be
        // repeated after every failure.
        remove_if_exists(&self.directory.join(REQUEST_FILE))?;

        let backup = &request.backup;
        if request.parts.contains(&Part::Config) {
            let config = backup.config.as_deref().unwrap_or_default();
            write_config_file(&self.config_path, config.as_bytes())?;
        }
        if request.parts.contains(&Part::Zones) || request.parts.contains(&Part::Sound) {
            let state = backup.merged_state(&now.saved_state(), &request.parts)?;
            let json = serde_json::to_vec_pretty(&StateFile::new(&state))
                .map_err(std::io::Error::other)?;
            write_private(&self.directory.join(STATE_FILE), &json)?;
        }
        if let (true, Some(users)) = (request.parts.contains(&Part::Users), &backup.users) {
            let json = serde_json::to_vec_pretty(users).map_err(std::io::Error::other)?;
            write_private(&self.directory.join(USERS_FILE), &json)?;
        }
        Ok(())
    }

    /// The server is up with the restored files.
    pub fn confirm_start(&self) {
        let _lock = self.lock.lock();
        let Some(undo) = self.read_json::<Undo>(UNDO_FILE) else {
            return;
        };
        self.finish(&undo, Outcome::Restored, None);
        info!(parts = ?undo.parts, "Backup restored");
    }

    /// The server cannot start with the restored files.
    pub fn roll_back(&self, reason: &str) {
        let _lock = self.lock.lock();
        self.undo(reason);
    }

    fn undo(&self, reason: &str) {
        let _ = remove_if_exists(&self.directory.join(REQUEST_FILE));
        let Some(undo) = self.read_json::<Undo>(UNDO_FILE) else {
            return;
        };
        let put = |path: &Path, content: &Option<String>, config: bool| match content {
            Some(text) if config => write_config_file(path, text.as_bytes()),
            Some(text) => write_private(path, text.as_bytes()),
            None => remove_if_exists(path),
        };
        let results = [
            put(&self.config_path, &undo.config, true),
            put(&self.directory.join(STATE_FILE), &undo.state, false),
            put(&self.directory.join(USERS_FILE), &undo.users, false),
        ];
        if let Some(error) = results.into_iter().find_map(std::io::Result::err) {
            // The undo file stays, and the next start tries again.
            warn!(%error, "Could not return to the files before the restore");
            return;
        }
        warn!(reason, "Backup not restored; the previous files are back");
        self.finish(&undo, Outcome::RolledBack, Some(reason.to_owned()));
    }

    fn finish(&self, undo: &Undo, outcome: Outcome, error: Option<String>) {
        let result = LastRestore {
            at: Utc::now(),
            outcome,
            backup_created_at: undo.backup_created_at,
            parts: undo.parts.clone(),
            error,
        };
        if let Err(error) = self.write_json(RESULT_FILE, &result) {
            warn!(%error, "Could not note the result of the restore");
        }
        if let Err(error) = remove_if_exists(&self.directory.join(UNDO_FILE)) {
            warn!(%error, "Could not finish the restore");
        }
    }

    fn current(&self) -> Result<Current> {
        Ok(Current {
            config: read_if_exists(&self.config_path)?,
            state: read_if_exists(&self.directory.join(STATE_FILE))?,
            users: read_if_exists(&self.directory.join(USERS_FILE))?,
        })
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let json = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
        Ok(write_private(&self.directory.join(name), &json)?)
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        let bytes = std::fs::read(self.directory.join(name)).ok()?;
        serde_json::from_slice(&bytes)
            .map_err(|error| warn!(file = name, %error, "Unreadable file"))
            .ok()
    }
}

/// The files of the server right now.
struct Current {
    config: Option<String>,
    state: Option<String>,
    users: Option<String>,
}

impl Current {
    fn saved_state(&self) -> SavedState {
        let parsed = self.state.as_deref().map(serde_json::from_str);
        parsed.and_then(std::result::Result::ok).unwrap_or_default()
    }
}

impl Backup {
    fn parse(bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Head {
            format: String,
            version: u32,
        }
        let head = serde_json::from_slice::<Head>(bytes).ok();
        let Some(head) = head.filter(|head| head.format == FORMAT) else {
            return Err(invalid("this is not a backup of Sonium"));
        };
        if head.version > VERSION {
            return Err(invalid("the backup comes from a later version of Sonium"));
        }
        serde_json::from_slice(bytes).map_err(|e| invalid(format!("the backup is damaged: {e}")))
    }

    fn info(&self, id: String, size: u64) -> BackupInfo {
        let count = |key: &str| self.state.as_ref()?.get(key)?.as_array().map(Vec::len);
        BackupInfo {
            id,
            created_at: self.created_at,
            reason: self.reason,
            sonium_version: self.sonium_version.clone(),
            size,
            parts: self.parts(),
            zones: count("groups"),
            speakers: count("clients"),
        }
    }

    fn parts(&self) -> Vec<Part> {
        Part::ALL
            .into_iter()
            .filter(|part| match part {
                Part::Config => self.config.is_some(),
                Part::Zones | Part::Sound => self.state.is_some(),
                Part::Users => self.users.is_some(),
            })
            .collect()
    }

    /// The server could start with this part.
    fn check(&self, part: Part) -> Result<()> {
        match part {
            Part::Config => {
                let text = self.config.as_deref().unwrap_or_default();
                toml::from_str::<ServerConfig>(text)
                    .map_err(anyhow::Error::from)
                    .and_then(|config| config.validate())
                    .map_err(|e| invalid(format!("the configuration is not valid: {e}")))
            }
            Part::Zones | Part::Sound => self.saved_state().map(|_| ()),
            Part::Users => {
                let json = self.users.as_ref().map(Value::to_string);
                UserStore::check_file(&json.unwrap_or_default()).map_err(invalid)
            }
        }
    }

    fn saved_state(&self) -> Result<SavedState> {
        let state = self.state.clone().unwrap_or_default();
        serde_json::from_value(state)
            .map_err(|e| invalid(format!("the zones and speakers are not readable: {e}")))
    }

    /// The state after restoring these parts.
    fn merged_state(&self, now: &SavedState, parts: &[Part]) -> Result<SavedState> {
        let old = self.saved_state()?;
        let (zones, sound) = (parts.contains(&Part::Zones), parts.contains(&Part::Sound));
        let mut state = now.clone();
        if sound {
            state.streams.clone_from(&old.streams);
            state.dsp_presets.clone_from(&old.dsp_presets);
            for client in &mut state.clients {
                if let Some(old) = find(&old.clients, &client.id) {
                    client.dsp.clone_from(&old.dsp);
                }
            }
        }
        if zones {
            let newer = state
                .clients
                .iter()
                .filter(|client| find(&old.clients, &client.id).is_none())
                .cloned()
                .map(|mut client| {
                    if !old.groups.iter().any(|group| group.id == client.group_id) {
                        client.group_id = "default".into();
                    }
                    client
                });
            let known = old.clients.iter().map(|client| PersistedClient {
                dsp: match find(&state.clients, &client.id) {
                    Some(now) => now.dsp.clone(),
                    None if sound => client.dsp.clone(),
                    None => None,
                },
                ..client.clone()
            });
            state.clients = known.chain(newer).collect();
            state.groups.clone_from(&old.groups);
        }
        Ok(state)
    }

    fn changes(&self, part: Part, now: &Current) -> Result<Vec<Change>> {
        match part {
            Part::Config => Ok(config_changes(
                now.config.as_deref().unwrap_or_default(),
                self.config.as_deref().unwrap_or_default(),
            )),
            Part::Zones => {
                let now = now.saved_state();
                let after = self.merged_state(&now, &[part])?;
                let mut changes = compare(
                    "zone",
                    &now.groups,
                    &after.groups,
                    |g| (g.id.clone(), g.name.clone()),
                    |a, b| {
                        fields(&[
                            ("name", a.name != b.name),
                            ("source", a.stream_id != b.stream_id),
                        ])
                    },
                );
                changes.extend(compare(
                    "speaker",
                    &now.clients,
                    &after.clients,
                    |c| {
                        (
                            c.id.clone(),
                            c.display_name.clone().unwrap_or(c.hostname.clone()),
                        )
                    },
                    |a, b| {
                        fields(&[
                            ("name", a.display_name != b.display_name),
                            ("volume", (a.volume, a.muted) != (b.volume, b.muted)),
                            ("latency", a.latency_ms != b.latency_ms),
                            ("zone", a.group_id != b.group_id),
                        ])
                    },
                ));
                Ok(changes)
            }
            Part::Sound => {
                let now = now.saved_state();
                let after = self.merged_state(&now, &[part])?;
                let mut changes = compare(
                    "speaker",
                    &now.clients,
                    &after.clients,
                    |c| {
                        (
                            c.id.clone(),
                            c.display_name.clone().unwrap_or(c.hostname.clone()),
                        )
                    },
                    |a, b| fields(&[("sound", a.dsp != b.dsp)]),
                );
                // A source without EQ may or may not be in the file.
                let with_eq = |state: &SavedState| {
                    let mut streams = state.streams.clone();
                    streams.retain(|s| !s.eq_bands.is_empty());
                    streams
                };
                changes.extend(compare(
                    "source_eq",
                    &with_eq(&now),
                    &with_eq(&after),
                    |s| (s.id.clone(), s.id.clone()),
                    |a, b| {
                        let same = (&a.eq_bands, a.eq_enabled) == (&b.eq_bands, b.eq_enabled);
                        fields(&[("sound", !same)])
                    },
                ));
                changes.extend(compare(
                    "preset",
                    &now.dsp_presets,
                    &after.dsp_presets,
                    |p| (p.id.clone(), p.name.clone()),
                    |a, b| {
                        fields(&[
                            ("name", a.name != b.name),
                            ("sound", a.settings != b.settings),
                        ])
                    },
                ));
                Ok(changes)
            }
            Part::Users => {
                let list = |file: &Value| -> Vec<Value> {
                    file["users"].as_array().cloned().unwrap_or_default()
                };
                let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
                let now: Value =
                    serde_json::from_str(now.users.as_deref().unwrap_or("{}")).unwrap_or_default();
                Ok(compare(
                    "user",
                    &list(&now),
                    &list(self.users.as_ref().unwrap_or(&Value::Null)),
                    |u| (text(&u["username"]), text(&u["username"])),
                    |a, b| {
                        fields(&[
                            ("role", a["role"] != b["role"]),
                            ("password", a["password_hash"] != b["password_hash"]),
                        ])
                    },
                ))
            }
        }
    }
}

fn find<'a>(clients: &'a [PersistedClient], id: &str) -> Option<&'a PersistedClient> {
    clients.iter().find(|client| client.id == id)
}

fn fields(changed: &[(&'static str, bool)]) -> Vec<&'static str> {
    changed
        .iter()
        .filter(|(_, c)| *c)
        .map(|(f, _)| *f)
        .collect()
}

/// What is new, gone or different, by ID.
fn compare<T>(
    what: &'static str,
    now: &[T],
    after: &[T],
    id_and_name: impl Fn(&T) -> (String, String),
    differences: impl Fn(&T, &T) -> Vec<&'static str>,
) -> Vec<Change> {
    let index = |items: &[T]| -> BTreeMap<String, usize> {
        let ids = items.iter().enumerate();
        ids.map(|(i, item)| (id_and_name(item).0, i)).collect()
    };
    let (old, new) = (index(now), index(after));
    let mut changes = vec![];
    for (id, i) in &new {
        let item = &after[*i];
        let name = id_and_name(item).1;
        match old.get(id) {
            None => changes.push(Change::new(ChangeKind::Added, what, name)),
            Some(j) => {
                let fields = differences(&now[*j], item);
                if !fields.is_empty() {
                    changes.push(Change {
                        fields,
                        ..Change::new(ChangeKind::Changed, what, name)
                    });
                }
            }
        }
    }
    for (id, j) in &old {
        if !new.contains_key(id) {
            let name = id_and_name(&now[*j]).1;
            changes.push(Change::new(ChangeKind::Removed, what, name));
        }
    }
    changes
}

/// Settings by their full name. Sources are found by their ID, not their place.
fn flatten(prefix: &str, value: &toml::Value, into: &mut BTreeMap<String, String>) {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                let name = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&name, value, into);
            }
        }
        toml::Value::String(text) => {
            into.insert(prefix.to_owned(), text.clone());
        }
        other => {
            into.insert(prefix.to_owned(), other.to_string());
        }
    }
}

fn config_changes(now: &str, after: &str) -> Vec<Change> {
    type Settings = BTreeMap<String, String>;
    let read = |text: &str| -> (Settings, BTreeMap<String, Settings>) {
        let mut table: toml::Table = toml::from_str(text).unwrap_or_default();
        let mut sources = BTreeMap::new();
        if let Some(toml::Value::Array(streams)) = table.remove("streams") {
            for stream in &streams {
                let id = stream.get("id").and_then(toml::Value::as_str);
                let mut settings = Settings::new();
                flatten("", stream, &mut settings);
                sources.insert(id.unwrap_or("default").to_owned(), settings);
            }
        }
        let mut settings = Settings::new();
        flatten("", &toml::Value::Table(table), &mut settings);
        (settings, sources)
    };
    fn settings(prefix: &str, now: &Settings, after: &Settings, changes: &mut Vec<Change>) {
        let mut names: Vec<&String> = now.keys().chain(after.keys()).collect();
        names.sort();
        names.dedup();
        for name in names {
            let (from, to) = (now.get(name), after.get(name));
            if from == to {
                continue;
            }
            let kind = match (from, to) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Removed,
                _ => ChangeKind::Changed,
            };
            changes.push(Change {
                from: from.cloned(),
                to: to.cloned(),
                ..Change::new(kind, "setting", format!("{prefix}{name}"))
            });
        }
    }

    let ((now, now_sources), (after, after_sources)) = (read(now), read(after));
    let mut changes = vec![];
    settings("", &now, &after, &mut changes);
    for (id, source) in &after_sources {
        match now_sources.get(id) {
            None => changes.push(Change::new(ChangeKind::Added, "source", id)),
            Some(old) => settings(&format!("{id}: "), old, source, &mut changes),
        }
    }
    for id in now_sources.keys() {
        if !after_sources.contains_key(id) {
            changes.push(Change::new(ChangeKind::Removed, "source", id));
        }
    }
    changes
}

// ── Files ─────────────────────────────────────────────────────────────────

fn read_if_exists(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Write a complete new file and swap it in, readable only for its owner.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    write_and_swap(path, contents, None)
}

fn write_and_swap(
    path: &Path,
    contents: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        replace_file(&temp, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            // The file is complete either way; this only makes the swap durable.
            let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// The configuration belongs to the user: it may be a link, have other
/// permissions, or be a single file mounted into a container.
fn write_config_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let permissions = std::fs::metadata(&path).ok().map(|m| m.permissions());
    if permissions.as_ref().is_some_and(|p| p.readonly()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is read-only", path.display()),
        ));
    }
    write_and_swap(&path, contents, permissions).or_else(|error| {
        // A mounted file cannot be replaced, and its directory may be read-only.
        if path.exists() {
            std::fs::write(&path, contents)
        } else {
            Err(error)
        }
    })
}
