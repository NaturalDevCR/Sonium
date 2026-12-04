//! Versioned operating presets resolve into the existing config and runtime.
use std::collections::BTreeMap;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sonium_transport::TransportMode;
use toml::{Table, Value};
use toml_edit::{table, value, Document, Item, TableLike};

use crate::config::SyncMode;

pub const PROFILE_VERSION: u32 = 1;
pub type ProfileDefinitions = BTreeMap<String, ProfileDefinition>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSelection {
    pub name: String,
    #[serde(default = "current_version")]
    pub version: u32,
    #[serde(default)]
    pub allow_experimental: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileDefinition {
    pub version: u32,
    pub base: String,
    pub latency_target_ms: Option<[u32; 2]>,
    #[serde(skip_serializing_if = "Table::is_empty")]
    pub server: Table,
    #[serde(skip_serializing_if = "Table::is_empty")]
    pub client: Table,
    #[serde(skip_serializing_if = "Table::is_empty")]
    pub sync: Table,
    #[serde(skip_serializing_if = "Table::is_empty")]
    pub stream: Table,
}

impl Default for ProfileDefinition {
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            base: "custom".into(),
            latency_target_ms: None,
            server: Table::new(),
            client: Table::new(),
            sync: Table::new(),
            stream: Table::new(),
        }
    }
}

fn current_version() -> u32 {
    PROFILE_VERSION
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProfileMetadata {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub latency_target_ms: Option<[u32; 2]>,
    pub clock_mode: Option<SyncMode>,
    pub transport: Option<TransportMode>,
    pub experimental: bool,
}

const CATALOG: [ProfileMetadata; 6] = [
    ProfileMetadata {
        name: "multiroom",
        label: "Multiroom",
        description: "Conservative buffering for music over conventional Ethernet and Wi-Fi.",
        latency_target_ms: Some([200, 1_000]),
        clock_mode: Some(SyncMode::Native),
        transport: Some(TransportMode::Tcp),
        experimental: false,
    },
    ProfileMetadata {
        name: "balanced",
        label: "Balanced",
        description: "Moderate buffering with a Linux system clock disciplined by NTP or Chrony.",
        latency_target_ms: Some([100, 300]),
        clock_mode: Some(SyncMode::System),
        transport: Some(TransportMode::Tcp),
        experimental: false,
    },
    ProfileMetadata {
        name: "professional",
        label: "Professional",
        description: "RTP/UDP for wired networks with an externally managed software PTP follower.",
        latency_target_ms: Some([20, 100]),
        clock_mode: Some(SyncMode::PtpSoftware),
        transport: Some(TransportMode::RtpUdp),
        experimental: false,
    },
    ProfileMetadata {
        name: "real_time",
        label: "Real-Time",
        description: "Strict RTP/UDP and hardware PTP. Requires a verified PHC and physical audio validation.",
        latency_target_ms: Some([2, 10]),
        clock_mode: Some(SyncMode::PtpHardware),
        transport: Some(TransportMode::RtpUdp),
        experimental: false,
    },
    ProfileMetadata {
        name: "resilient",
        label: "Resilient",
        description: "Adaptive buffering and experimental RIST recovery for impaired links.",
        latency_target_ms: Some([100, 500]),
        clock_mode: None,
        transport: Some(TransportMode::Rist),
        experimental: true,
    },
    ProfileMetadata {
        name: "custom",
        label: "Custom",
        description: "Uses the ordinary Sonium defaults and the settings you specify.",
        latency_target_ms: None,
        clock_mode: None,
        transport: None,
        experimental: false,
    },
];

pub fn catalog() -> [ProfileMetadata; 6] {
    CATALOG
}

fn built_in(name: &str) -> Option<ProfileMetadata> {
    CATALOG.into_iter().find(|preset| preset.name == name)
}

fn template(name: &str, configured_sync: Option<&Table>) -> anyhow::Result<Table> {
    let preset = built_in(name).with_context(|| format!("unknown operating profile '{name}'"))?;
    let mut defaults = match name {
        "multiroom" => toml::from_str("[server.audio]\nbuffer_ms = 1000\nchunk_ms = 20")?,
        "balanced" => toml::from_str("[server.audio]\nbuffer_ms = 300\nchunk_ms = 20")?,
        "professional" | "real_time" => {
            toml::from_str("[server.audio]\nbuffer_ms = 200\nchunk_ms = 10")?
        }
        "resilient" => toml::from_str(
            "[server.audio]\nbuffer_ms = 500\nchunk_ms = 20\n\
             [server.auto_buffer]\nenabled = true\nmin_ms = 300\nmax_ms = 1500\nstep_down_ms = 0",
        )?,
        _ => Table::new(),
    };
    if let Some(transport) = preset.transport {
        let transport = Table::from_iter([("mode".into(), Value::try_from(transport)?)]);
        if let Some(server) = defaults.get_mut("server").and_then(Value::as_table_mut) {
            server.insert("transport".into(), transport.into());
        }
    }
    let mut sync = Table::new();
    if let Some(clock_mode) = preset.clock_mode {
        sync.insert("mode".into(), Value::try_from(clock_mode)?);
    }
    if name == "real_time" {
        sync.insert("strict".into(), true.into());
        sync.insert("max_uncertainty_ms".into(), 2.into());
    }
    if name == "resilient" && !configured_sync.is_some_and(|sync| sync.contains_key("mode")) {
        let mut clocks = vec![SyncMode::System, SyncMode::Native];
        if let Some(ptp) = configured_sync.and_then(|sync| subtable(sync, "ptp")) {
            clocks.insert(0, SyncMode::PtpSoftware);
            if !ptp
                .get("arbitrary_timescale_is_utc")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                clocks.insert(0, SyncMode::PtpHardware);
            }
        }
        sync.insert("mode".into(), Value::try_from(clocks[0])?);
        sync.insert("fallback".into(), Value::try_from(&clocks[1..])?);
    }
    if !sync.is_empty() {
        defaults.insert("sync".into(), sync.into());
    }
    Ok(defaults)
}

fn subtable<'a>(parent: &'a Table, key: &str) -> Option<&'a Table> {
    parent.get(key).and_then(Value::as_table)
}

fn overlay(base: &mut Table, explicit: Table) {
    for (key, value) in explicit {
        match (base.get_mut(&key), value) {
            (Some(Value::Table(existing)), Value::Table(value)) => overlay(existing, value),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn validate_version(version: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        version == PROFILE_VERSION,
        "unsupported operating profile version {version}; supported version is {PROFILE_VERSION}"
    );
    Ok(())
}

fn fields_allowed(values: &Table, allowed: &[&str], scope: &str) -> anyhow::Result<()> {
    for key in values.keys() {
        anyhow::ensure!(
            allowed.contains(&key.as_str()),
            "{scope}.{key} is outside operating profile scope"
        );
    }
    Ok(())
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        (1..=48).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
            && built_in(name).is_none(),
        "invalid or reserved custom operating profile name '{name}'"
    );
    Ok(())
}

fn validate_definitions(profiles: &ProfileDefinitions) -> anyhow::Result<()> {
    anyhow::ensure!(
        profiles.len() <= 32,
        "at most 32 custom operating profiles are supported"
    );
    for (name, profile) in profiles {
        validate_name(name)?;
        validate_version(profile.version).with_context(|| format!("profile '{name}'"))?;
        anyhow::ensure!(
            built_in(&profile.base).is_some(),
            "profile '{name}' must inherit from a built-in preset"
        );
        if let Some([min, max]) = profile.latency_target_ms {
            anyhow::ensure!(
                min > 0 && max >= min,
                "profile '{name}' latency_target_ms must be an increasing positive range"
            );
        }
        fields_allowed(
            &profile.server,
            &["audio", "auto_buffer", "transport"],
            "profiles.server",
        )?;
        fields_allowed(
            &profile.client,
            &[
                "latency_ms",
                "max_resample_correction_ppm",
                "experimental_callback",
                "realtime_priority",
            ],
            "profiles.client",
        )?;
        fields_allowed(
            &profile.stream,
            &["codec", "sample_format", "buffer_ms", "chunk_ms"],
            "profiles.stream",
        )?;
        // Type-check inactive definitions too. Constraints depending on the
        // complete configuration run after selection and explicit overrides.
        let _: crate::config::SyncConfig = profile.sync.clone().try_into()?;
        for (key, value) in &profile.server {
            match key.as_str() {
                "audio" => {
                    let _: crate::config::AudioConfig = value.clone().try_into()?;
                }
                "auto_buffer" => {
                    let _: crate::config::AutoBufferConfig = value.clone().try_into()?;
                }
                "transport" => {
                    let _: sonium_transport::TransportConfig = value.clone().try_into()?;
                }
                _ => unreachable!("checked server profile fields"),
            }
        }
        let _: crate::config::ClientConfig = profile.client.clone().try_into()?;
        let _: crate::config::StreamSource = profile.stream.clone().try_into()?;
    }
    Ok(())
}

fn read_selection(raw: &Table) -> anyhow::Result<Option<ProfileSelection>> {
    raw.get("profile")
        .cloned()
        .map(Value::try_into)
        .transpose()
        .map_err(Into::into)
}

pub fn selection(raw: &str) -> anyhow::Result<Option<ProfileSelection>> {
    read_selection(&toml::from_str(raw).context("Invalid TOML")?)
}

/// Edit only the selection table so the draft retains existing TOML comments.
pub fn select_profile(raw: &str, selected: &ProfileSelection) -> anyhow::Result<String> {
    validate_version(selected.version)?;
    let mut doc: Document = raw.parse().context("Invalid TOML")?;
    if doc.get("profile").is_none() {
        doc["profile"] = table();
    }
    let profile = doc["profile"]
        .as_table_like_mut()
        .context("profile must be a table")?;
    profile.insert("name", value(&selected.name));
    profile.insert("version", value(i64::from(selected.version)));
    profile.insert("allow_experimental", value(selected.allow_experimental));
    Ok(doc.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProfileEdit {
    Create { name: String, base: String },
    Duplicate { source: String, name: String },
    Rename { source: String, name: String },
    Import { name: String, definition: String },
    Export { name: String },
}

#[derive(Debug, Serialize)]
pub struct ProfileEditResult {
    pub draft: String,
    pub exported: Option<String>,
}

/// Transform a draft without writing the file or changing its running profile.
pub fn edit_profiles(raw: &str, edit: ProfileEdit) -> anyhow::Result<ProfileEditResult> {
    let mut document: Document = raw.parse().context("Invalid TOML")?;
    let parsed: Table = toml::from_str(raw).context("Invalid TOML")?;
    let mut definitions: ProfileDefinitions = parsed
        .get("profiles")
        .cloned()
        .map(Value::try_into)
        .transpose()?
        .unwrap_or_default();
    if let ProfileEdit::Export { name } = edit {
        let definition = definitions
            .get(&name)
            .with_context(|| format!("custom profile '{name}' does not exist"))?;
        validate_definitions(&definitions)?;
        return Ok(ProfileEditResult {
            draft: raw.into(),
            exported: Some(toml::to_string_pretty(definition)?),
        });
    }

    let (name, definition, source, renamed) = match edit {
        ProfileEdit::Create { name, base } => (
            name,
            ProfileDefinition {
                base,
                ..ProfileDefinition::default()
            },
            None,
            false,
        ),
        ProfileEdit::Duplicate { source, name } => {
            let definition = if built_in(&source).is_some() {
                ProfileDefinition {
                    base: source.clone(),
                    ..ProfileDefinition::default()
                }
            } else {
                definitions
                    .get(&source)
                    .cloned()
                    .with_context(|| format!("custom profile '{source}' does not exist"))?
            };
            (name, definition, Some(source), false)
        }
        ProfileEdit::Rename { source, name } => {
            let definition = definitions
                .remove(&source)
                .with_context(|| format!("custom profile '{source}' does not exist"))?;
            anyhow::ensure!(name != source, "choose a different custom profile name");
            (name, definition, Some(source), true)
        }
        ProfileEdit::Import { name, definition } => {
            let raw: Table =
                toml::from_str(&definition).context("invalid profile definition TOML")?;
            anyhow::ensure!(
                raw.contains_key("version"),
                "imported profiles require a version"
            );
            (name, raw.try_into()?, None, false)
        }
        ProfileEdit::Export { .. } => unreachable!("export returns above"),
    };
    validate_name(&name)?;
    anyhow::ensure!(
        !definitions.contains_key(&name),
        "custom profile '{name}' already exists"
    );
    definitions.insert(name.clone(), definition.clone());
    validate_definitions(&definitions)?;

    if document.get("profiles").is_none() {
        document["profiles"] = table();
    }
    let profiles = document["profiles"]
        .as_table_like_mut()
        .context("profiles must be a table")?;
    let existing = source.as_ref().and_then(|source| {
        if renamed {
            profiles.remove(source)
        } else {
            profiles.get(source).cloned()
        }
    });
    let item = match existing {
        Some(item) => item,
        None => Item::Table(toml_edit::ser::to_document(&definition)?.as_table().clone()),
    };
    profiles.insert(&name, item);
    if let Some(source) = source.filter(|_| renamed) {
        rewrite_profile_references(&mut document, &source, &name);
    }
    Ok(ProfileEditResult {
        draft: document.to_string(),
        exported: None,
    })
}

fn rewrite_profile_references(doc: &mut Document, source: &str, name: &str) {
    fn rename(table: &mut dyn TableLike, key: &str, source: &str, name: &str) {
        if table.get(key).and_then(Item::as_str) == Some(source) {
            table.insert(key, value(name));
        }
    }

    if let Some(profile) = doc.get_mut("profile").and_then(Item::as_table_like_mut) {
        rename(profile, "name", source, name);
    }
    if let Some(streams) = doc.get_mut("streams") {
        if let Some(array) = streams.as_array_of_tables_mut() {
            for stream in array.iter_mut() {
                rename(stream, "profile", source, name);
            }
        } else if let Some(array) = streams.as_array_mut() {
            for stream in array
                .iter_mut()
                .filter_map(toml_edit::Value::as_inline_table_mut)
            {
                rename(stream, "profile", source, name);
            }
        }
    }
}

pub(crate) fn is_real_time(
    selection: Option<&ProfileSelection>,
    profiles: &ProfileDefinitions,
) -> bool {
    selection.is_some_and(|selected| {
        selected.name == "real_time"
            || profiles
                .get(&selected.name)
                .is_some_and(|p| p.base == "real_time")
    })
}

pub(crate) fn resolve(raw: &str, server: bool) -> anyhow::Result<Table> {
    let mut explicit: Table = toml::from_str(raw).context("Invalid TOML")?;
    let profiles: ProfileDefinitions = explicit
        .get("profiles")
        .cloned()
        .map(Value::try_into)
        .transpose()?
        .unwrap_or_default();
    validate_definitions(&profiles)?;
    let mut resolved = Table::new();
    if let Some(selected) = read_selection(&explicit)? {
        validate_version(selected.version)?;
        let definition = profiles.get(&selected.name);
        let base = definition.map_or(selected.name.as_str(), |p| p.base.as_str());
        let mut sync = definition.map_or_else(Table::new, |p| p.sync.clone());
        if let Some(overrides) = subtable(&explicit, "sync") {
            overlay(&mut sync, overrides.clone());
        }
        resolved = template(base, Some(&sync))?;
        if !server {
            resolved.remove("server");
            resolved.insert("realtime_priority".into(), false.into());
        }
        if let Some(definition) = definition {
            let mut settings = Table::from_iter([("sync".into(), definition.sync.clone().into())]);
            if server {
                settings.insert("server".into(), definition.server.clone().into());
            } else {
                settings.extend(definition.client.clone());
            }
            overlay(&mut resolved, settings);
        }
    }
    if server {
        resolve_streams(&mut explicit, &profiles)?;
    }
    overlay(&mut resolved, explicit);
    Ok(resolved)
}

fn resolve_streams(raw: &mut Table, profiles: &ProfileDefinitions) -> anyhow::Result<()> {
    let Some(streams) = raw.get_mut("streams").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for stream in streams.iter_mut().filter_map(Value::as_table_mut) {
        let Some(profile) = stream.get("profile").and_then(Value::as_str) else {
            continue;
        };
        let definition = profiles.get(profile);
        let base = definition.map_or(profile, |p| p.base.as_str());
        let preset = template(base, None)?;
        let mut media = subtable(&preset, "server")
            .and_then(|server| subtable(server, "audio"))
            .cloned()
            .unwrap_or_default();
        if let Some(definition) = definition {
            anyhow::ensure!(
                definition.sync.is_empty()
                    && !definition.server.contains_key("transport")
                    && !definition.server.contains_key("auto_buffer"),
                "stream profile '{profile}' contains shared clock, transport or auto-buffer settings"
            );
            overlay(&mut media, definition.stream.clone());
        }
        overlay(&mut media, std::mem::take(stream));
        *stream = media;
    }
    Ok(())
}

/// Paths set explicitly in the areas managed by operating profiles.
pub fn override_paths(raw: &str) -> anyhow::Result<Vec<String>> {
    fn collect(prefix: &str, value: &Value, out: &mut Vec<String>) {
        if let Value::Table(table) = value {
            for (key, value) in table {
                collect(&format!("{prefix}.{key}"), value, out);
            }
        } else {
            out.push(prefix.to_owned());
        }
    }

    let raw: Table = toml::from_str(raw).context("Invalid TOML")?;
    let mut out = Vec::new();
    if let Some(sync) = raw.get("sync") {
        collect("sync", sync, &mut out);
    }
    if let Some(server) = subtable(&raw, "server") {
        for key in ["audio", "auto_buffer", "transport"] {
            if let Some(value) = server.get(key) {
                collect(&format!("server.{key}"), value, &mut out);
            }
        }
    }
    if let Some(streams) = raw.get("streams").and_then(Value::as_array) {
        for (index, stream) in streams.iter().enumerate() {
            if let Some(stream) = stream.as_table() {
                for key in ["profile", "buffer_ms", "chunk_ms", "codec", "sample_format"] {
                    if let Some(value) = stream.get(key) {
                        collect(&format!("streams[{index}].{key}"), value, &mut out);
                    }
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ClientConfig, ServerConfig};

    #[test]
    fn all_presets_resolve_with_declared_requirements() {
        for preset in catalog() {
            let mut raw = format!(
                "[profile]\nname = '{}'\nallow_experimental = {}\n",
                preset.name, preset.experimental
            );
            if preset.clock_mode.is_some_and(SyncMode::is_ptp) {
                raw.push_str("[sync.ptp]\ninterface = 'eth0'\n");
            }
            let server = ServerConfig::parse(&raw).unwrap();
            let client = ClientConfig::parse(&raw).unwrap();
            if let Some(transport) = preset.transport {
                assert_eq!(server.server.transport.mode, transport);
            }
            assert_eq!(server.sync.mode, client.sync.mode);
            assert_eq!(client.realtime_priority, Some(false));
            assert_eq!(
                server.requires_strict_profile_transport(),
                preset.name == "real_time"
            );
            if let Some(clock) = preset.clock_mode {
                assert_eq!(server.sync.mode, clock);
            }
        }
    }

    #[test]
    fn profile_guards_require_explicit_capability_and_experiment_settings() {
        for raw in [
            "[profile]\nname = 'multiroom'\nversion = 2",
            "[profile]\nname = 'unknown'",
            "[profile]\nname = 'resilient'",
            "[profile]\nname = 'professional'",
            "[profile]\nname = 'real_time'\n[sync]\nmode = 'native'",
            "[profile]\nname = 'real_time'\n[sync.ptp]\ninterface = 'eth0'\n[server.transport]\nmode = 'tcp'",
            "[profile]\nname = 'custom'\n[server.transport]\nmode = 'rist'",
            "[profiles.legacy]\n[profiles.legacy.server]\nbind = '127.0.0.1'",
        ] {
            assert!(ServerConfig::parse(raw).is_err(), "{raw}");
        }
        assert!(ServerConfig::parse("[server.transport]\nmode = 'rist'").is_ok());
        let resilient = ServerConfig::parse(
            "[profile]\nname = 'resilient'\nallow_experimental = true\n[sync.ptp]\ninterface = 'eth0'",
        ).unwrap();
        assert_eq!(resilient.sync.mode, SyncMode::PtpHardware);
        assert_eq!(
            resilient.sync.fallback,
            [SyncMode::PtpSoftware, SyncMode::System, SyncMode::Native]
        );
        assert!(resilient.server.auto_buffer.enabled);
    }

    #[test]
    fn custom_defaults_and_stream_overrides_are_scoped() {
        let raw = r#"
[profile]
name = 'lobby'
[profiles.lobby]
version = 1
base = 'multiroom'
[profiles.lobby.server.audio]
buffer_ms = 850
[profiles.lobby.client]
max_resample_correction_ppm = 300
[profiles.lobby.stream]
codec = 'pcm'
buffer_ms = 600
[server.audio]
buffer_ms = 750
[[streams]]
profile = 'lobby'
buffer_ms = 500
"#;
        let server = ServerConfig::parse(raw).unwrap();
        assert_eq!(server.server.audio.buffer_ms, 750);
        assert_eq!(server.streams[0].codec, "pcm");
        assert_eq!(server.effective_chunk_ms(&server.streams[0]), 20);
        assert_eq!(server.effective_buffer_ms(&server.streams[0]), 500);
        assert_eq!(
            override_paths(raw).unwrap(),
            [
                "server.audio.buffer_ms",
                "streams[0].buffer_ms",
                "streams[0].profile"
            ]
        );
        assert!(
            ServerConfig::parse(&format!("{raw}\n[profiles.lobby.sync]\nmode = 'system'")).is_err()
        );
        let client = ClientConfig::parse(
            "[profile]\nname = 'lobby'\n[profiles.lobby.client]\nmax_resample_correction_ppm = 300\nrealtime_priority = true",
        ).unwrap();
        assert_eq!(client.max_resample_correction_ppm, 300);
        assert_eq!(client.realtime_priority, Some(true));
    }

    #[test]
    fn document_edit_round_trips_custom_profiles_and_renames_assignments() {
        let original = "[profile]\nname = 'old'\n[profiles.old]\nversion = 1\nbase = 'multiroom'\n[profiles.old.stream]\ncodec = 'pcm'\n[[streams]]\nprofile = 'old'\n";
        let draft = edit_profiles(
            original,
            ProfileEdit::Rename {
                source: "old".into(),
                name: "new".into(),
            },
        )
        .unwrap()
        .draft;
        assert_eq!(selection(&draft).unwrap().unwrap().name, "new");
        assert_eq!(
            ServerConfig::parse(&draft).unwrap().streams[0]
                .profile
                .as_deref(),
            Some("new")
        );
        let saved = edit_profiles(&draft, ProfileEdit::Export { name: "new".into() })
            .unwrap()
            .exported
            .unwrap();
        let imported = edit_profiles(
            "",
            ProfileEdit::Import {
                name: "imported".into(),
                definition: saved,
            },
        )
        .unwrap();
        let parsed = ServerConfig::parse(&imported.draft).unwrap();
        assert_eq!(parsed.profiles["imported"].base, "multiroom");
        assert!(edit_profiles(
            &draft,
            ProfileEdit::Duplicate {
                source: "old".into(),
                name: "existing".into()
            }
        )
        .is_err());
        assert!(edit_profiles(
            "",
            ProfileEdit::Create {
                name: "balanced".into(),
                base: "custom".into()
            }
        )
        .is_err());
    }

    #[test]
    fn draft_preserves_unrelated_comments_and_explicit_settings() {
        let original = "# Adapter settings\nprofile = { name = 'custom' }\n[server.audio]\n# Keep this buffer\nbuffer_ms = 650\n";
        let selected = ProfileSelection {
            name: "multiroom".into(),
            version: 1,
            allow_experimental: false,
        };
        let draft = select_profile(original, &selected).unwrap();
        assert_eq!(selection(&draft).unwrap(), Some(selected));
        assert!(draft.contains("# Keep this buffer\nbuffer_ms = 650"));
        assert_eq!(
            ServerConfig::parse(&draft).unwrap().server.audio.buffer_ms,
            650
        );
    }
}
