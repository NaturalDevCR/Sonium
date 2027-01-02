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

pub(crate) const STATE_FILE: &str = "sonium-state.json";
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
    /// Speaker processing, unless it was never used.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::dsp::lenient"
    )]
    pub dsp: Option<crate::dsp::PersistedDsp>,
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

/// Everything that survives a restart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedState {
    pub groups: Vec<PersistedGroup>,
    pub clients: Vec<PersistedClient>,
    #[serde(default)]
    pub streams: Vec<PersistedStream>,
    /// Sounds that users saved for the speaker processing.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::dsp::lenient_presets"
    )]
    pub dsp_presets: Vec<crate::dsp::DspPreset>,
}

#[derive(Serialize)]
pub(crate) struct StateFile<'a> {
    version: u32,
    #[serde(flatten)]
    state: &'a SavedState,
}

impl<'a> StateFile<'a> {
    pub fn new(state: &'a SavedState) -> Self {
        Self {
            version: CURRENT_VERSION,
            state,
        }
    }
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
    pub fn load(&self) -> SavedState {
        if !self.path.exists() {
            return SavedState::default();
        }
        match self.try_load() {
            Ok(state) => {
                info!(
                    path = %self.path.display(),
                    groups = state.groups.len(),
                    clients = state.clients.len(),
                    streams = state.streams.len(),
                    "Loaded persisted state"
                );
                state
            }
            Err(e) => {
                warn!(path = %self.path.display(), "Failed to load state file: {e} — starting fresh");
                self.set_aside();
                SavedState::default()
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

    fn try_load(&self) -> anyhow::Result<SavedState> {
        let raw = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Persist the current state to disk.
    pub fn save(&self, state: &SavedState) {
        let file = StateFile::new(state);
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

    fn groups(ids: &[&str]) -> SavedState {
        let group = |id: &&str| PersistedGroup {
            id: id.to_string(),
            name: id.to_string(),
            stream_id: "default".into(),
        };
        SavedState {
            groups: ids.iter().map(group).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_unreadable_state_file_is_kept_aside() {
        let dir = tempdir().unwrap();
        let store = PersistenceStore::new(dir.path());
        let truncated = r#"{"version":1,"groups":[{"id":"kitchen","na"#;
        std::fs::write(dir.path().join(STATE_FILE), truncated).unwrap();

        assert!(store.load().groups.is_empty());
        store.save(&groups(&["new"]));

        let files = files(dir.path());
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(store.load().groups[0].id, "new");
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
        store.save(&groups(&["old"]));
        let mut open = std::fs::File::open(dir.path().join(STATE_FILE)).unwrap();

        store.save(&groups(&["new"]));

        let mut seen = String::new();
        open.read_to_string(&mut seen).unwrap();
        assert!(seen.contains("\"old\""), "the old file was modified");
        assert_eq!(store.load().groups[0].id, "new");
        assert_eq!(files(dir.path()), [STATE_FILE], "no temporary files left");
    }
}
