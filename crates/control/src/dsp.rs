//! Speaker processing of a client, as the server knows it.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sonium_protocol::messages::{DspConfig, DspReport, DspSettings};

/// Shown with every client. The settings are only part of `GET /clients/:id/dsp`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientDsp {
    /// The client can process audio, as far as known from its last connection.
    pub supported: bool,
    pub enabled: bool,
    /// What the client reported last. Nothing while it is disconnected.
    pub report: Option<DspReport>,
    #[serde(skip)]
    pub settings: Arc<DspSettings>,
    #[serde(skip)]
    pub revision: u64,
}

impl ClientDsp {
    /// What the client has to be told, if it can process audio at all.
    pub fn config(&self) -> Option<DspConfig> {
        self.supported.then(|| DspConfig {
            revision: self.revision,
            enabled: self.enabled,
            settings: self.enabled.then(|| (*self.settings).clone()),
        })
    }

    pub fn latency_us(&self) -> u32 {
        self.report.as_ref().map_or(0, |r| r.latency_us)
    }
}

/// The part that survives a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedDsp {
    pub enabled: bool,
    pub settings: DspSettings,
}

/// The settings of a later version may not be readable. That must not cost the whole state file.
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PersistedDsp>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| {
        serde_json::from_value(value)
            .map_err(|error| tracing::warn!(%error, "Ignoring unreadable speaker processing"))
            .ok()
    }))
}

impl ClientDsp {
    pub(crate) fn restore(saved: Option<&PersistedDsp>) -> Self {
        // Settings of another version may be out of range here.
        let Some(saved) = saved.filter(|s| s.settings.validate().is_ok()) else {
            return Self::default();
        };
        Self {
            enabled: saved.enabled,
            settings: Arc::new(saved.settings.clone()),
            ..Default::default()
        }
    }

    pub(crate) fn to_persisted(&self) -> Option<PersistedDsp> {
        let changed = self.enabled || *self.settings != DspSettings::default();
        changed.then(|| PersistedDsp {
            enabled: self.enabled,
            settings: (*self.settings).clone(),
        })
    }
}

/// A sound that can be used for any speaker.
///
/// The settings never contain those of the speaker itself (channels, crossovers, delays), which
/// depend on where it stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DspPreset {
    pub id: String,
    pub name: String,
    #[serde(default, skip_deserializing)]
    pub builtin: bool,
    pub settings: DspSettings,
}

pub const MAX_PRESETS: usize = 100;
const MAX_PRESET_NAME: usize = 60;

impl DspPreset {
    pub fn builtin() -> Vec<Self> {
        sonium_dsp::Preset::ALL
            .iter()
            .map(|preset| {
                let name = format!("{preset:?}");
                Self {
                    id: name.to_lowercase(),
                    name,
                    builtin: true,
                    settings: DspSettings::preset(*preset),
                }
            })
            .collect()
    }

    /// A preset with a new ID, or why it is not possible.
    pub fn new(name: &str, mut settings: DspSettings) -> Result<Self, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_PRESET_NAME {
            return Err(format!("a name has 1 to {MAX_PRESET_NAME} characters"));
        }
        if Self::builtin().iter().any(|p| p.is_called(name)) {
            return Err(format!("{name} is a built-in preset"));
        }
        settings.validate().map_err(|error| error.to_string())?;
        settings.speaker = Default::default();
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_owned(),
            builtin: false,
            settings,
        })
    }

    pub fn is_called(&self, name: &str) -> bool {
        self.name.to_lowercase() == name.to_lowercase()
    }
}

/// Leaves out what this version cannot read, like [`lenient`].
pub(crate) fn lenient_presets<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<DspPreset>, D::Error> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .filter_map(|value| {
            let preset: DspPreset = serde_json::from_value(value)
                .map_err(|error| tracing::warn!(%error, "Ignoring unreadable preset"))
                .ok()?;
            preset.settings.validate().is_ok().then_some(preset)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::PersistedClient;

    fn saved(dsp: serde_json::Value) -> PersistedClient {
        serde_json::from_value(serde_json::json!({
            "id": "a", "hostname": "a", "volume": 40, "muted": false, "latency_ms": 0,
            "group_id": "default", "last_seen": "2026-01-01T00:00:00Z", "dsp": dsp,
        }))
        .unwrap()
    }

    #[test]
    fn unreadable_or_invalid_settings_do_not_cost_the_client() {
        let good = saved(serde_json::json!({"enabled": true, "settings": {}}));
        assert!(ClientDsp::restore(good.dsp.as_ref()).enabled);

        let bands = serde_json::json!([{"enabled": true, "kind": "from_2030", "freq": 1, "q": 1}]);
        let newer = serde_json::json!({"enabled": true, "settings": {"eq": {"bands": bands}}});
        let client = saved(newer);
        assert_eq!((client.volume, client.dsp), (40, None));

        let settings = serde_json::json!({"limiter": {"drive_db": 99.0}});
        let invalid = saved(serde_json::json!({"enabled": true, "settings": settings}));
        assert!(!ClientDsp::restore(invalid.dsp.as_ref()).enabled);
    }
}
