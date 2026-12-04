//! Read-only Admin previews of versioned operating profiles.

use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sonium_common::{
    config::{ServerConfig, SyncMode},
    operating_profile::{
        self, ProfileEdit, ProfileEditResult, ProfileMetadata, ProfileSelection, PROFILE_VERSION,
    },
};
use sonium_transport::TransportMode;

use super::ConfigApiState;
use crate::clock_status::{ClockStatus, ProviderStatus, ReferenceState};

/// Server-wide timing values from one resolved configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileValues {
    pub clock_mode: SyncMode,
    pub fallback: Vec<SyncMode>,
    pub transport: TransportMode,
    pub buffer_ms: u32,
    pub chunk_ms: u32,
    pub output_prefill_ms: u32,
    pub auto_buffer: bool,
    pub auto_buffer_step_down_ms: u32,
    pub strict_clock: bool,
    pub strict_transport: bool,
    #[serde(skip)]
    selection: Option<ProfileSelection>,
    #[serde(skip)]
    config_key: Option<[u8; 32]>,
    #[serde(skip)]
    clock_key: Option<[u8; 32]>,
    #[serde(skip)]
    transport_key: Option<[u8; 32]>,
}

impl ProfileValues {
    pub fn from_config(config: &ServerConfig) -> Self {
        let server = &config.server;
        Self {
            clock_mode: config.sync.mode,
            fallback: config.sync.fallback.clone(),
            transport: server.transport.mode,
            buffer_ms: server.audio.buffer_ms,
            chunk_ms: server.audio.chunk_ms,
            output_prefill_ms: server.audio.output_prefill_ms,
            auto_buffer: server.auto_buffer.enabled,
            auto_buffer_step_down_ms: server.auto_buffer.step_down_ms,
            strict_clock: config.sync.strict,
            strict_transport: config.requires_strict_profile_transport(),
            selection: config.profile.clone(),
            config_key: fingerprint(config),
            clock_key: fingerprint(&config.sync),
            transport_key: fingerprint(&(&server.bind, server.stream_port, &server.transport)),
        }
    }
}

// Compare the staged document against startup without retaining a second copy
// of private configuration values in the state used by this API.
fn fingerprint(value: &impl Serialize) -> Option<[u8; 32]> {
    serde_json::to_vec(value)
        .ok()
        .map(|bytes| Sha256::digest(bytes).into())
}

fn matches_key(
    running: Option<&ProfileValues>,
    key: impl Fn(&ProfileValues) -> Option<[u8; 32]>,
    staged: &ProfileValues,
) -> bool {
    running
        .and_then(&key)
        .zip(key(staged))
        .is_some_and(|(a, b)| a == b)
}

#[derive(Serialize)]
pub(super) struct CatalogResponse {
    version: u32,
    profiles: [ProfileMetadata; 6],
    running: Option<ProfileValues>,
    running_selection: Option<ProfileSelection>,
    effective: EffectiveProfile,
}

pub(super) async fn get_catalog(State(state): State<ConfigApiState>) -> Json<CatalogResponse> {
    let effective = LivePlayback::read(&state).effective(
        state
            .server
            .as_ref()
            .map(|server| server.clock_status())
            .as_ref(),
    );
    let running = state.running_profile;
    let running_selection = running.as_ref().and_then(|values| values.selection.clone());
    Json(CatalogResponse {
        version: PROFILE_VERSION,
        profiles: operating_profile::catalog(),
        running,
        running_selection,
        effective,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviewRequest {
    config: String,
    profile: Option<ProfileSelection>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PreviewStatus {
    Available,
    AvailableWithWarnings,
    Experimental,
    Unsupported,
    Degraded,
}

#[derive(Serialize)]
struct Recommendation {
    name: &'static str,
    reason: &'static str,
}

#[derive(Serialize)]
pub(super) struct PreviewResponse {
    draft: String,
    selection: Option<ProfileSelection>,
    status: PreviewStatus,
    valid: bool,
    values: Option<ProfileValues>,
    overrides: Vec<String>,
    warnings: Vec<String>,
    recommendation: Option<Recommendation>,
    requires_restart: bool,
    effective: EffectiveProfile,
    latency_target_ms: Option<[u32; 2]>,
}

pub(super) async fn post_preview(
    State(state): State<ConfigApiState>,
    Json(request): Json<PreviewRequest>,
) -> Json<PreviewResponse> {
    Json(preview(&state, request))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileDocumentRequest {
    config: String,
    edit: ProfileEdit,
}

pub(super) async fn post_document(
    Json(request): Json<ProfileDocumentRequest>,
) -> Result<Json<ProfileEditResult>, (StatusCode, String)> {
    operating_profile::edit_profiles(&request.config, request.edit)
        .map(Json)
        .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, format!("{error:#}")))
}

fn preview(state: &ConfigApiState, request: PreviewRequest) -> PreviewResponse {
    let PreviewRequest { config, profile } = request;
    let live = LivePlayback::read(state);
    let clock = state.server.as_ref().map(|server| server.clock_status());
    let mut preview = PreviewResponse {
        selection: profile.clone(),
        draft: config,
        status: PreviewStatus::Unsupported,
        valid: false,
        values: None,
        overrides: Vec::new(),
        warnings: Vec::new(),
        recommendation: None,
        requires_restart: false,
        effective: live.effective(clock.as_ref()),
        latency_target_ms: None,
    };
    if let Some(selected) = &profile {
        match operating_profile::select_profile(&preview.draft, selected) {
            Ok(draft) => preview.draft = draft,
            Err(error) => {
                preview.warnings.push(format!("{error:#}"));
                return preview;
            }
        }
    }
    if profile.is_none() {
        preview.selection = operating_profile::selection(&preview.draft).ok().flatten();
    }
    preview.overrides = operating_profile::override_paths(&preview.draft).unwrap_or_default();
    let config = match ServerConfig::parse(&preview.draft) {
        Ok(config) => config,
        Err(error) => {
            preview.warnings.push(format!("{error:#}"));
            return preview;
        }
    };

    preview.latency_target_ms = config.profile.as_ref().and_then(|selection| {
        let custom = config.profiles.get(&selection.name);
        custom
            .and_then(|profile| profile.latency_target_ms)
            .or_else(|| {
                let base = custom.map_or(selection.name.as_str(), |profile| profile.base.as_str());
                operating_profile::catalog()
                    .into_iter()
                    .find(|profile| profile.name == base)
                    .and_then(|profile| profile.latency_target_ms)
            })
    });
    let values = ProfileValues::from_config(&config);
    let running = state.running_profile.as_ref();
    let clock_check = check_clock(
        &values,
        &config.sync,
        matches_key(running, |values| values.clock_key, &values),
        clock.as_ref(),
        &mut preview.warnings,
    );
    let transport_check = check_transport(
        &values,
        matches_key(running, |values| values.transport_key, &values),
        &live,
        &mut preview.warnings,
    );
    if values.strict_transport {
        preview.warnings.push(
            "The Real-Time latency target needs calibrated physical audio measurements. This preview checks configuration and observed software timing.".into(),
        );
    }
    if config.streams.iter().any(|stream| {
        config.effective_buffer_ms(stream) != values.buffer_ms
            || config.effective_chunk_ms(stream) != values.chunk_ms
    }) {
        preview
            .warnings
            .push("Some streams use their own buffer or chunk settings.".into());
    }
    preview.requires_restart = !matches_key(running, |values| values.config_key, &values);
    if preview.requires_restart {
        preview.warnings.push(
            "Applying the staged configuration requires a server restart and reconnects active clients.".into(),
        );
    }
    preview.status = if [clock_check, transport_check].contains(&PreviewStatus::Unsupported) {
        PreviewStatus::Unsupported
    } else if [clock_check, transport_check].contains(&PreviewStatus::Degraded) {
        PreviewStatus::Degraded
    } else if transport_check == PreviewStatus::Experimental {
        PreviewStatus::Experimental
    } else if !preview.warnings.is_empty() {
        PreviewStatus::AvailableWithWarnings
    } else {
        PreviewStatus::Available
    };
    preview.valid = true;
    preview.recommendation = recommend(clock.as_ref(), &live);
    preview.values = Some(values);
    preview
}

fn check_clock(
    values: &ProfileValues,
    config: &sonium_common::config::SyncConfig,
    same_clock: bool,
    clock: Option<&ClockStatus>,
    warnings: &mut Vec<String>,
) -> PreviewStatus {
    if values.clock_mode == SyncMode::Native {
        return PreviewStatus::Available;
    }
    if !cfg!(target_os = "linux") {
        warnings.push("The selected reference clock requires Linux.".into());
        if values.fallback.contains(&SyncMode::Native) {
            warnings.push("The configured native fallback is available on this platform.".into());
            return PreviewStatus::Degraded;
        }
        return PreviewStatus::Unsupported;
    }
    let Some(clock) = clock.filter(|_| same_clock) else {
        if values.clock_mode == SyncMode::PtpHardware
            && config
                .ptp
                .as_ref()
                .and_then(|ptp| sonium_sync::external_clock::hardware_timestamping(&ptp.interface))
                == Some(false)
        {
            warnings.push(
                "The selected interface does not report usable hardware timestamping or a PHC."
                    .into(),
            );
            return if values.fallback.is_empty() {
                PreviewStatus::Unsupported
            } else {
                PreviewStatus::Degraded
            };
        }
        warnings.push("The staged reference clock needs matching live observations.".into());
        return PreviewStatus::AvailableWithWarnings;
    };
    if clock.configured_mode != values.clock_mode {
        warnings.push(
            "The staged reference clock differs from the current clock supervision policy.".into(),
        );
        return PreviewStatus::AvailableWithWarnings;
    }
    let provider = clock
        .providers
        .iter()
        .find(|provider| provider.mode == values.clock_mode);
    if clock.effective_mode != Some(values.clock_mode)
        || clock.state != ReferenceState::Synchronized
    {
        let warning = provider.and_then(|provider| provider.warning.clone());
        warnings.push(
            warning
                .unwrap_or_else(|| "The requested reference clock awaits synchronization.".into()),
        );
        return PreviewStatus::Degraded;
    }
    if provider.is_none_or(|provider| provider.status != ProviderStatus::Available)
        || (values.clock_mode == SyncMode::PtpHardware
            && (clock.measurements.hardware_timestamping != Some(true)
                || clock.measurements.phc_device.is_none()))
    {
        warnings.push(
            "The selected reference clock still needs verification of its prerequisites.".into(),
        );
        return PreviewStatus::AvailableWithWarnings;
    }
    PreviewStatus::Available
}

#[derive(Serialize)]
struct EffectiveProfile {
    clock_mode: Option<SyncMode>,
    transport: Option<TransportMode>,
    observed_clients: usize,
    max_device_latency_ms: Option<f64>,
    max_playout_error_p95_ms: Option<f64>,
}

#[derive(Default)]
struct LivePlayback {
    transport: Option<TransportMode>,
    has_udp_port: bool,
    reports: usize,
    udp_packets: bool,
    drops_or_underruns: bool,
    network_impairment: bool,
    clock_or_device_pressure: bool,
    max_device_latency_us: Option<u32>,
    max_playout_error_p95_us: Option<u32>,
}

impl LivePlayback {
    fn effective(&self, clock: Option<&ClockStatus>) -> EffectiveProfile {
        EffectiveProfile {
            clock_mode: clock.and_then(|clock| clock.effective_mode),
            transport: self.transport,
            observed_clients: self.reports,
            max_device_latency_ms: self.max_device_latency_us.map(|us| f64::from(us) / 1_000.0),
            max_playout_error_p95_ms: self
                .max_playout_error_p95_us
                .map(|us| f64::from(us) / 1_000.0),
        }
    }

    fn read(state: &ConfigApiState) -> Self {
        let Some(server) = &state.server else {
            return Self::default();
        };
        let mut live = Self {
            transport: Some(server.transport_mode()),
            has_udp_port: server.server_udp_port() != 0,
            ..Self::default()
        };
        for client in server
            .all_clients()
            .into_iter()
            .filter(|client| client.is_connected())
        {
            if let Some(report) = client.health.filter(|report| {
                report.playout_sampled == Some(true)
                    || report
                        .playout_deadline_misses
                        .is_some_and(|misses| misses > 0)
                    || report.underrun_count > 0
            }) {
                live.reports += 1;
                live.udp_packets |= report.rtp_packets_received > 0;
                live.drops_or_underruns |= report.underrun_count > 0
                    || report
                        .playout_deadline_misses
                        .is_some_and(|misses| misses > 0);
                live.network_impairment |= report.rtp_sequence_gaps > 0
                    || report.rtp_concealed_packets > 0
                    || report.jitter_ms
                        >= sonium_protocol::messages::jitter_warning_ms(
                            report.target_playout_latency_ms,
                        );
                live.clock_or_device_pressure |= report.callback_starvation_count > 0
                    || report.audio_callback_xrun_count > 0
                    || report
                        .clock_uncertainty_us
                        .zip(report.buffer_depth_ms.checked_mul(1_000))
                        .is_some_and(|(uncertainty, buffered)| {
                            buffered > 0 && uncertainty > buffered
                        })
                    || report.audio_device_drift_ppm.is_some_and(|drift| {
                        drift.unsigned_abs()
                            > sonium_common::config::ClientConfig::default()
                                .max_resample_correction_ppm
                    });
                if report.playout_sampled == Some(true) {
                    live.max_playout_error_p95_us = live
                        .max_playout_error_p95_us
                        .max(Some(report.playout_error_us_p95));
                    if report.output_latency_us > 0 {
                        live.max_device_latency_us = live
                            .max_device_latency_us
                            .max(Some(report.output_latency_us));
                    }
                }
            }
        }
        live
    }
}

fn check_transport(
    values: &ProfileValues,
    same_transport: bool,
    live: &LivePlayback,
    warnings: &mut Vec<String>,
) -> PreviewStatus {
    if values.transport == TransportMode::QuicDgram {
        warnings.push("QUIC media transport is unavailable in this version.".into());
        return PreviewStatus::Unsupported;
    }
    let uses_udp = matches!(
        values.transport,
        TransportMode::RtpUdp | TransportMode::Rist
    );
    if same_transport
        && live
            .transport
            .is_some_and(|mode| mode != values.transport || (uses_udp && !live.has_udp_port))
    {
        warnings.push("The configured transport needs a matching active server listener.".into());
        return PreviewStatus::Degraded;
    }
    if uses_udp && !(same_transport && live.has_udp_port && live.udp_packets) {
        warnings.push("The staged UDP transport needs matching client packet evidence.".into());
    }
    if values.transport == TransportMode::Rist {
        warnings.push("Sonium's RIST transport is experimental.".into());
        return PreviewStatus::Experimental;
    }
    PreviewStatus::Available
}

fn recommend(clock: Option<&ClockStatus>, live: &LivePlayback) -> Option<Recommendation> {
    if live.reports == 0 {
        return None;
    }
    if live.drops_or_underruns {
        return Some(Recommendation {
            name: "multiroom",
            reason: "Connected clients reported deadline misses or underruns. Multiroom provides conservative buffering to evaluate before lowering latency.",
        });
    }
    if live.clock_or_device_pressure {
        return Some(Recommendation {
            name: "multiroom",
            reason: "Connected clients reported callback, clock uncertainty or device drift issues. Keep conservative buffering while those issues are measured.",
        });
    }
    if live.network_impairment {
        return Some(Recommendation {
            name: "resilient",
            reason: "Connected clients reported packet gaps, concealment or elevated network jitter. Evaluate its adaptive buffer and experimental RIST recovery on this link.",
        });
    }
    let clock = clock?;
    let (name, reason) = match (clock.state, clock.effective_mode, live.transport) {
        (ReferenceState::Synchronized, Some(SyncMode::System), Some(TransportMode::Tcp)) =>
            ("balanced", "The server reports a synchronized system clock and connected clients report software playout over the current TCP configuration."),
        (ReferenceState::Synchronized, Some(SyncMode::PtpSoftware), Some(TransportMode::RtpUdp))
            if live.has_udp_port && live.udp_packets =>
            ("professional", "The server reports synchronized software PTP and connected clients report UDP packets and software playout."),
        (ReferenceState::Native, Some(SyncMode::Native), Some(TransportMode::Tcp)) =>
            ("multiroom", "Native clock synchronization and TCP match the running configuration with sampled client playout."),
        _ => return None,
    };
    Some(Recommendation { name, reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{header, Request},
    };
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tower::ServiceExt;

    #[tokio::test]
    async fn profile_document_edits_only_the_submission_and_returns_validation_errors() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("sonium.toml");
        let original = "# unchanged\n";
        std::fs::write(&path, original).unwrap();
        let auth = crate::UserStore::load_or_init(directory.path(), Some("admin-password".into()))
            .unwrap();
        let user = auth.authenticate("admin", "admin-password").unwrap();
        let token = auth.create_token(&user, 1);
        let app = super::super::router(ConfigApiState {
            config_path: path.clone(),
            auth,
            reload_tx: None,
            server: None,
            running_profile: None,
        });
        let request = |config: &str, edit: Value| {
            Request::post("/config/profiles/document")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"config": config, "edit": edit}).to_string(),
                ))
                .unwrap()
        };
        let response = app
            .clone()
            .oneshot(request(
                original,
                json!({
                    "action": "create", "name": "studio", "base": "multiroom"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64_000).await.unwrap()).unwrap();
        let draft = body["draft"].as_str().unwrap();
        assert!(draft.contains("[profiles.studio]"), "{draft}");
        assert_eq!(body["exported"], Value::Null);
        let response = app
            .oneshot(request(
                draft,
                json!({
                    "action": "rename", "source": "missing", "name": "another"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn changed_reference_configuration_does_not_reuse_live_verification() {
        let directory = tempdir().unwrap();
        let original = "[sync]\nmode = 'system'\nmax_uncertainty_ms = 20\n";
        let running = ServerConfig::parse(original).unwrap();
        let server = Arc::new(crate::ServerState::new(
            Arc::new(crate::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let mut health = ClockStatus::from_config(&running.sync);
        health.activate(SyncMode::System, 0);
        server.set_clock_status(health);
        let state = ConfigApiState {
            config_path: directory.path().join("sonium.toml"),
            auth: crate::UserStore::load_or_init(directory.path(), Some("admin-password".into()))
                .unwrap(),
            reload_tx: None,
            server: Some(server),
            running_profile: Some(ProfileValues::from_config(&running)),
        };
        let initial = preview(
            &state,
            PreviewRequest {
                config: original.into(),
                profile: None,
            },
        );
        let changed = preview(
            &state,
            PreviewRequest {
                config: original.replace("20", "10"),
                profile: None,
            },
        );
        assert!(!initial.requires_restart);
        assert!(changed.requires_restart);
        assert!(initial.valid && changed.valid);
        if cfg!(target_os = "linux") {
            assert_eq!(serde_json::to_value(initial.status).unwrap(), "available");
            assert!(changed
                .warnings
                .iter()
                .any(|warning| warning.contains("needs matching live observations")));
        } else {
            assert_eq!(serde_json::to_value(changed.status).unwrap(), "unsupported");
        }
    }
}
