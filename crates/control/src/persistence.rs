//! State persistence — saves/loads groups and per-client settings to/from
//! `sonium-state.json` alongside `sonium.toml`.
//!
//! The file is small (< 10 KB for typical deployments) so synchronous disk I/O
//! is fine; we never call this on the hot audio path.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sonium_protocol::messages::EqBand;
use std::io::Write;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use crate::auth::replace_file;

const STATE_FILE: &str = "sonium-state.json";
const CURRENT_VERSION: u32 = 1;

// ── Persisted types ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedGroup {
    pub id: String,
    pub name: String,
    pub stream_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedClient {
    pub id: String,
    pub hostname: String,
    /// Optional display name set by the operator (overrides hostname in the UI).
    #[serde(default)]
    pub display_name: Option<String>,
    pub volume: u8,
    pub muted: bool,
    pub latency_ms: i32,
    #[serde(default)]
    pub observability_enabled: bool,
    pub group_id: String,
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedStream {
    pub id: String,
    /// Per-stream EQ bands (empty = flat).
    #[serde(default)]
    pub eq_bands: Vec<EqBand>,
    /// Whether the EQ is enabled for this stream.
    #[serde(default)]
    pub eq_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StateFile {
    version: u32,
    groups: Vec<PersistedGroup>,
    clients: Vec<PersistedClient>,
    #[serde(default)]
    streams: Vec<PersistedStream>,
}

/// Replace the contents of a file the operator owns, in one step where the
/// file system allows it, so that a crash cannot leave half a file.
///
/// Keeps the file's permissions, and writes through a symbolic link.
pub(crate) fn replace_contents(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}-{}.tmp", uuid::Uuid::new_v4()));
    // A file that is mounted on its own (Docker), or one in a directory that
    // is not writable, can only be overwritten in place.
    let Ok(mut file) = std::fs::File::create_new(&temp) else {
        return std::fs::write(&path, contents);
    };
    let staged = (|| {
        file.write_all(contents)?;
        if let Ok(existing) = std::fs::metadata(&path) {
            std::fs::set_permissions(&temp, existing.permissions())?;
        }
        file.sync_all()
    })();
    drop(file);
    let result = staged
        .and_then(|()| replace_file(&temp, &path).or_else(|_| std::fs::write(&path, contents)));
    let _ = std::fs::remove_file(&temp);
    result
}

// ── PersistenceStore ──────────────────────────────────────────────────────

/// Thin wrapper around the JSON state file.
///
/// Load once at startup with [`PersistenceStore::load_or_empty`], then call
/// [`PersistenceStore::save`] after every mutation that should survive a restart.
pub struct PersistenceStore {
    path: PathBuf,
}

impl PersistenceStore {
    /// Create a store pointing at `<config_dir>/sonium-state.json`.
    pub fn new(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(STATE_FILE),
        }
    }

    /// Load persisted state from disk.  Returns an empty state if the file
    /// does not exist yet (first run) or is unreadable.
    pub fn load(
        &self,
    ) -> (
        Vec<PersistedGroup>,
        Vec<PersistedClient>,
        Vec<PersistedStream>,
    ) {
        if !self.path.exists() {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        match self.try_load() {
            Ok((groups, clients, streams)) => {
                info!(
                    path = %self.path.display(),
                    groups = groups.len(),
                    clients = clients.len(),
                    streams = streams.len(),
                    "Loaded persisted state"
                );
                (groups, clients, streams)
            }
            Err(e) => {
                warn!(path = %self.path.display(), "Failed to load state file: {e} — starting fresh");
                self.set_aside();
                (Vec::new(), Vec::new(), Vec::new())
            }
        }
    }

    /// Keep a file we cannot read, which the next save would otherwise replace.
    fn set_aside(&self) {
        let stamp = Utc::now().format("%Y%m%dT%H%M%S%3f");
        let kept = self
            .path
            .with_file_name(format!("{STATE_FILE}.corrupt-{stamp}"));
        match std::fs::rename(&self.path, &kept) {
            Ok(()) => warn!(path = %kept.display(), "Unreadable state file kept for recovery"),
            Err(e) => warn!("Could not set the unreadable state file aside: {e}"),
        }
    }

    fn try_load(
        &self,
    ) -> anyhow::Result<(
        Vec<PersistedGroup>,
        Vec<PersistedClient>,
        Vec<PersistedStream>,
    )> {
        let raw = std::fs::read_to_string(&self.path)?;
        let file: StateFile = serde_json::from_str(&raw)?;
        Ok((file.groups, file.clients, file.streams))
    }

    /// Persist the current groups, clients and streams to disk.
    pub fn save(
        &self,
        groups: &[PersistedGroup],
        clients: &[PersistedClient],
        streams: &[PersistedStream],
    ) {
        let file = StateFile {
            version: CURRENT_VERSION,
            groups: groups.to_vec(),
            clients: clients.to_vec(),
            streams: streams.to_vec(),
        };
        match serde_json::to_string_pretty(&file) {
            Ok(json) => {
                if let Err(e) = self.replace(json.as_bytes()) {
                    warn!(path = %self.path.display(), "Failed to save state: {e}");
                }
            }
            Err(e) => warn!("Failed to serialize state: {e}"),
        }
    }

    /// Write a complete new file and swap it in, so that a crash leaves either
    /// the old state or the new one, never half a file.
    ///
    /// Deliberately no fsync: this runs on every volume change, and on an SD
    /// card it would stall the server for long enough to interrupt audio.
    fn replace(&self, contents: &[u8]) -> std::io::Result<()> {
        let temp = self
            .path
            .with_file_name(format!(".{STATE_FILE}-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = std::fs::File::create_new(&temp)?;
            file.write_all(contents)?;
            drop(file);
            replace_file(&temp, &self.path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn group(id: &str) -> PersistedGroup {
        PersistedGroup {
            id: id.into(),
            name: id.into(),
            stream_id: "default".into(),
        }
    }

    #[test]
    fn an_unreadable_state_file_is_kept_aside() {
        let dir = tempdir().unwrap();
        let store = PersistenceStore::new(dir.path());
        let truncated = r#"{"version":1,"groups":[{"id":"kitchen","na"#;
        std::fs::write(dir.path().join(STATE_FILE), truncated).unwrap();

        assert!(store.load().0.is_empty());
        store.save(&[group("new")], &[], &[]);

        let files = files(dir.path());
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(store.load().0[0].id, "new");
        let kept = files.iter().find(|f| f.contains("corrupt")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(kept)).unwrap(),
            truncated
        );
    }

    /// The old file must stay complete until the new one is: a reader that has
    /// it open keeps seeing the old contents, so it was replaced, not rewritten.
    #[test]
    fn saving_replaces_the_file_instead_of_rewriting_it() {
        use std::io::Read;
        let dir = tempdir().unwrap();
        let store = PersistenceStore::new(dir.path());
        store.save(&[group("old")], &[], &[]);
        let mut open = std::fs::File::open(dir.path().join(STATE_FILE)).unwrap();

        store.save(&[group("new")], &[], &[]);

        let mut seen = String::new();
        open.read_to_string(&mut seen).unwrap();
        assert!(seen.contains("\"old\""), "the old file was modified");
        assert_eq!(store.load().0[0].id, "new");
        assert_eq!(files(dir.path()), [STATE_FILE], "no temporary files left");
    }

    #[cfg(unix)]
    #[test]
    fn replacing_contents_keeps_permissions_and_links() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempdir().unwrap();
        let (file, link) = (dir.path().join("real.toml"), dir.path().join("link.toml"));
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&file, &link).unwrap();

        replace_contents(&link, b"new").unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert!(link.is_symlink());
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(files(dir.path()).len(), 2);

        // Also works for a file that does not exist yet.
        replace_contents(&dir.path().join("first.toml"), b"new").unwrap();
    }
}
