//! REST handlers for diagnostics (admin-only).
//!
//!   GET  /diagnostics                        — everything that is wrong now
//!   GET  /diagnostics/zones/:id?seconds=60   — how the speakers of a zone did
//!   POST /diagnostics/clicks                 — play clicks on `client_ids`
//!   GET  /diagnostics/report                 — to attach to an issue, without secrets

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    middleware,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sonium_common::config::ServerConfig;
use tokio::sync::oneshot;

use crate::auth::UserStore;
use crate::auth_api::require_admin_auth;
use crate::backup::BackupStore;
use crate::backup_api::{blocking, Refusal};
use crate::diagnostics::{
    free_space, redact_source, redact_text, server_findings, Diagnosis, Finding, ServerFacts,
};
use crate::health_history::KEPT;
use crate::media::{AnnouncementMode, PlayMediaRequest, CLICKS};
use crate::ServerState;

#[derive(Clone)]
pub struct DiagnosticsState {
    pub state: Arc<ServerState>,
    pub backups: Arc<BackupStore>,
    /// The configuration file as the server read it.
    pub loaded_config: Option<String>,
}

pub fn router(state: DiagnosticsState, auth: Arc<UserStore>) -> Router {
    Router::new()
        .route("/diagnostics", get(get_diagnostics))
        .route("/diagnostics/zones/:id", get(get_zone))
        .route("/diagnostics/clicks", post(post_clicks))
        .route("/diagnostics/report", get(get_report))
        .layer(middleware::from_fn_with_state(auth, require_admin_auth))
        .with_state(state)
}

impl DiagnosticsState {
    /// Findings about the server, sources and speakers, worst first.
    async fn diagnose(&self) -> Result<Diagnosis, Refusal> {
        let (state, loaded) = (self.state.clone(), self.loaded_config.clone());
        // Looks at files, so not on a thread that sends audio.
        blocking(&self.backups, move |backups| {
            let mut diagnosis = Diagnosis::new(&state, Instant::now(), KEPT);
            let mut findings = server_findings(&facts(backups, loaded.as_deref()));
            findings.append(&mut diagnosis.findings);
            findings.sort_by_key(|finding| finding.severity);
            diagnosis.findings = findings;
            diagnosis
        })
        .await
    }
}

fn facts(backups: &BackupStore, loaded: Option<&str>) -> ServerFacts {
    let on_disk = std::fs::read_to_string(backups.config_path()).ok();
    // Comments change nothing.
    let settings =
        |text: Option<&str>| toml::from_str::<toml::Table>(text.unwrap_or_default()).ok();
    ServerFacts {
        free_bytes: free_space(backups.directory()),
        log_bytes: ["sonium.log", "sonium.log.1"]
            .iter()
            .filter_map(|name| std::fs::metadata(backups.directory().join(name)).ok())
            .map(|m| m.len())
            .sum(),
        restart_pending: settings(on_disk.as_deref()) != settings(loaded),
        last_restore: backups.restore_status().last,
    }
}

async fn get_diagnostics(State(s): State<DiagnosticsState>) -> Result<Response, Refusal> {
    let diagnosis = s.diagnose().await?;
    Ok(Json(json!({
        "window_s": KEPT.as_secs(),
        "findings": diagnosis.findings,
        "speakers": diagnosis.speakers,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct ZoneQuery {
    seconds: Option<u64>,
}

async fn get_zone(
    State(s): State<DiagnosticsState>,
    Path(id): Path<String>,
    Query(query): Query<ZoneQuery>,
) -> Result<Response, Refusal> {
    if s.state.get_group(&id).is_none() {
        return Err((StatusCode::NOT_FOUND, "zone not found".into()));
    }
    let window = query.seconds.map_or(KEPT, Duration::from_secs).min(KEPT);
    let state = s.state.clone();
    let diagnosis = blocking(&s.backups, move |_| {
        Diagnosis::new(&state, Instant::now(), window).for_zone(&id)
    });
    Ok(Json(diagnosis.await?).into_response())
}

#[derive(Deserialize)]
struct ClicksBody {
    client_ids: Vec<String>,
    volume: Option<u8>,
}

async fn post_clicks(State(s): State<DiagnosticsState>, Json(body): Json<ClicksBody>) -> Response {
    let refuse = |status: StatusCode, why: &str| (status, why.to_owned()).into_response();
    if body.volume.is_some_and(|volume| volume > 100) {
        return refuse(StatusCode::BAD_REQUEST, "volume must be between 0 and 100");
    }
    let mut client_ids = vec![];
    for id in body.client_ids {
        match s.state.get_client(&id) {
            None => return refuse(StatusCode::NOT_FOUND, "speaker not found"),
            Some(client) if client.is_connected() && !client_ids.contains(&id) => {
                client_ids.push(id);
            }
            Some(_) => {}
        }
    }
    if client_ids.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "none of the speakers is connected");
    }
    let unavailable = || {
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "this server cannot play clicks",
        )
    };
    let Some(backend) = s.state.media_backend() else {
        return unavailable();
    };
    let (respond_to, answer) = oneshot::channel();
    let request = PlayMediaRequest {
        url: CLICKS.into(),
        client_ids,
        volume: body.volume,
        mode: Some(AnnouncementMode::Replace),
        duck_db: None,
        attack_ms: None,
        release_ms: None,
        respond_to,
    };
    if backend.send(request).await.is_err() {
        return unavailable();
    }
    match answer.await {
        Ok(Ok(session)) => (StatusCode::CREATED, Json(session)).into_response(),
        Ok(Err(why)) => refuse(StatusCode::INTERNAL_SERVER_ERROR, &why),
        Err(_) => unavailable(),
    }
}

// ── Support report ────────────────────────────────────────────────────────

async fn get_report(State(s): State<DiagnosticsState>) -> Result<Response, Refusal> {
    let diagnosis = s.diagnose().await?;
    let text = std::fs::read_to_string(s.backups.config_path()).unwrap_or_default();
    let parsed = toml::from_str::<ServerConfig>(&text);
    let mut streams = s.state.all_streams();
    streams.sort_by(|a, b| a.id.cmp(&b.id));
    let mut sources: Vec<String> = streams.iter().map(|stream| stream.source.clone()).collect();
    if let Ok(config) = &parsed {
        sources.extend(config.streams.iter().map(|stream| stream.source.clone()));
    }

    let findings: Vec<Value> = diagnosis
        .findings
        .iter()
        .map(|finding| report_finding(finding, &sources))
        .collect();
    let clients: Vec<Value> = s
        .state
        .all_clients()
        .iter()
        .map(|client| {
            json!({
                "name": client.label(), "connected": client.is_connected(),
                "client": client.client_name, "version": client.version,
                "os": client.os, "arch": client.arch, "latency_ms": client.latency_ms,
                "dsp_supported": client.dsp.supported, "dsp_enabled": client.dsp.enabled,
                "health": client.health,
                "check": diagnosis.speakers.iter().find(|check| check.id == client.id),
            })
        })
        .collect();
    let streams: Vec<Value> = streams
        .iter()
        .map(|stream| {
            let errors = s.state.source_errors(&stream.id, None);
            let errors: Vec<String> = errors.iter().map(|e| redact_text(e, &sources)).collect();
            json!({
                "id": stream.id, "source": redact_source(&stream.source), "codec": stream.codec,
                "format": stream.format, "buffer_ms": stream.buffer_ms,
                "chunk_ms": stream.chunk_ms, "status": stream.status, "errors": errors,
            })
        })
        .collect();

    let mut report = json!({
        "report": "sonium", "version": env!("CARGO_PKG_VERSION"),
        "created_at": chrono::Utc::now(), "uptime_s": s.state.uptime_secs(),
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "transport": s.state.transport_mode(), "findings": findings,
        "sources": streams, "speakers": clients,
    });
    match parsed {
        Ok(config) => report["config"] = report_config(config),
        // The message quotes the line, whatever is in it.
        Err(error) => {
            let line = error
                .span()
                .map(|span| 1 + text[..span.start.min(text.len())].matches('\n').count());
            report["config_error"] = match line {
                Some(line) => format!("the configuration is not valid in line {line}").into(),
                None => "the configuration is not valid".into(),
            };
        }
    }
    let name = chrono::Utc::now().format("attachment; filename=\"sonium-report-%Y%m%d-%H%M.json\"");
    let headers = [
        (header::CONTENT_TYPE, "application/json".to_owned()),
        (header::CONTENT_DISPOSITION, name.to_string()),
        (header::CACHE_CONTROL, "no-store".to_owned()),
    ];
    let body = serde_json::to_vec_pretty(&report).unwrap_or_default();
    Ok((headers, body).into_response())
}

fn report_finding(finding: &Finding, sources: &[String]) -> Value {
    let mut finding = serde_json::to_value(finding).unwrap_or_default();
    if let Some(error) = finding["evidence"]["error"].as_str() {
        finding["evidence"]["error"] = redact_text(error, sources).into();
    }
    finding
}

/// Only known settings: the types of the configuration have no room for others.
fn report_config(mut config: ServerConfig) -> Value {
    for stream in &mut config.streams {
        stream.source = redact_source(&stream.source);
    }
    serde_json::to_value(config).unwrap_or_default()
}
