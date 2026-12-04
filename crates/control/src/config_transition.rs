//! Persist an admin-staged profile and restore the prior configuration if the
//! next server process cannot start its clock or listeners.
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sonium_common::config::ServerConfig;

static CONFIG_WRITE: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize)]
struct RollbackRecord {
    staged_digest: [u8; 32],
    previous: Option<String>,
}

pub struct ConfigTransition {
    path: PathBuf,
    staged_digest: [u8; 32],
}

fn profile_config(config: &ServerConfig) -> bool {
    config.profile.is_some()
        || !config.profiles.is_empty()
        || config.streams.iter().any(|stream| stream.profile.is_some())
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn resolved_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Ok(real_path) => Ok(real_path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::path::absolute(path),
        Err(error) => Err(error),
    }
}

fn rollback_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".profile-rollback");
    name.into()
}

fn digest(content: &str) -> [u8; 32] {
    Sha256::digest(content).into()
}

fn read_record(path: &Path) -> anyhow::Result<Option<RollbackRecord>> {
    read_optional(&rollback_path(path))?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(Into::into)
}

fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut draft = tempfile::NamedTempFile::new_in(parent)?;
    match fs::metadata(path) {
        Ok(meta) => draft.as_file().set_permissions(meta.permissions())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    draft.write_all(contents)?;
    draft.as_file().sync_all()?;
    draft.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn save(path: &Path, body: &str, config: &ServerConfig) -> anyhow::Result<()> {
    let _guard = CONFIG_WRITE.lock();
    let path = resolved_path(path)?;
    let current = read_optional(&path)?;
    if current.as_deref() == Some(body) {
        return Ok(());
    }
    let prior = current.as_deref().map(ServerConfig::parse).transpose();
    let record_path = rollback_path(&path);
    let existing_record = read_record(&path)?.filter(|record| {
        current
            .as_deref()
            .is_some_and(|raw| digest(raw) == record.staged_digest)
    });
    let is_transition = existing_record.is_some()
        || profile_config(config)
        || prior
            .as_ref()
            .is_ok_and(|config| config.as_ref().is_some_and(profile_config));
    if is_transition && prior.is_ok() {
        let previous = match &existing_record {
            Some(record) => record.previous.clone(),
            None => current,
        };
        let record = RollbackRecord {
            previous,
            staged_digest: digest(body),
        };
        atomic_write(&record_path, &serde_json::to_vec(&record)?)?;
        if let Err(error) = atomic_write(&path, body.as_bytes()) {
            if let Some(record) = &existing_record {
                atomic_write(&record_path, &serde_json::to_vec(record)?)?;
            } else {
                fs::remove_file(&record_path)?;
            }
            return Err(error.into());
        }
        tracing::info!(path = %path.display(), "Operating profile changes staged for startup");
    } else {
        atomic_write(&path, body.as_bytes())?;
    }
    Ok(())
}

impl ConfigTransition {
    pub fn pending(path: &Path) -> anyhow::Result<Option<Self>> {
        let _guard = CONFIG_WRITE.lock();
        let path = resolved_path(path)?;
        let Some(record) = read_record(&path)? else {
            return Ok(None);
        };
        Ok(read_optional(&path)?
            .filter(|raw| digest(raw) == record.staged_digest)
            .map(|_| Self {
                path,
                staged_digest: record.staged_digest,
            }))
    }

    fn finish(&self, rollback: bool) -> anyhow::Result<bool> {
        let _guard = CONFIG_WRITE.lock();
        let Some(record) = read_record(&self.path)? else {
            return Ok(false);
        };
        if record.staged_digest != self.staged_digest
            || !read_optional(&self.path)?.is_some_and(|raw| digest(&raw) == self.staged_digest)
        {
            return Ok(false);
        }
        if rollback {
            match record.previous {
                Some(previous) => atomic_write(&self.path, previous.as_bytes())?,
                None => fs::remove_file(&self.path)?,
            }
        }
        fs::remove_file(rollback_path(&self.path))?;
        Ok(true)
    }

    pub fn complete(&self) -> anyhow::Result<bool> {
        self.finish(false)
    }

    pub fn rollback(&self) -> anyhow::Result<bool> {
        self.finish(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_config(path: &Path, config: &str) {
        save(path, config, &ServerConfig::parse(config).unwrap()).unwrap();
    }

    #[test]
    fn multiple_saves_roll_back_to_the_last_running_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sonium.toml");
        fs::write(&path, "# original\n").unwrap();
        save_config(&path, "[profile]\nname = 'multiroom'");
        save_config(&path, "[profile]\nname = 'custom'");
        let transition = ConfigTransition::pending(&path).unwrap().unwrap();
        assert!(transition.rollback().unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "# original\n");
        assert!(!rollback_path(&path).exists());
    }

    #[test]
    fn completed_or_externally_edited_transitions_do_not_roll_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sonium.toml");
        save_config(&path, "[profile]\nname = 'multiroom'");
        let transition = ConfigTransition::pending(&path).unwrap().unwrap();
        assert!(transition.complete().unwrap());
        assert!(!transition.rollback().unwrap());
        save_config(&path, "[profile]\nname = 'custom'");
        let transition = ConfigTransition::pending(&path).unwrap().unwrap();
        fs::write(&path, "# manual edit\n").unwrap();
        assert!(!transition.rollback().unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "# manual edit\n");
    }

    #[test]
    fn a_failed_first_config_restores_file_absence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sonium.toml");
        save_config(&path, "[profile]\nname = 'multiroom'");
        assert!(ConfigTransition::pending(&path)
            .unwrap()
            .unwrap()
            .rollback()
            .unwrap());
        assert!(!path.exists());
        assert!(!rollback_path(&path).exists());
    }
}
