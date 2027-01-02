//! `axum` REST handlers for the control API.
//!
//! Mount with [`router`] inside the server's `axum` application.
//! All handlers share [`AppState`] via `axum::extract::State`.

use crate::announcements::{AnnouncementError, AnnouncementIntent, AnnouncementLifecycle};
use crate::auth::{UserStore, WsTicketIssueError};
use crate::auth_api::{AuthUser, RawToken};
use crate::state::ServerState;
use axum::{
    extract::{DefaultBodyLimit, Path, Query, Request, State, WebSocketUpgrade},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, patch, post, put},
    Extension, Router,
};
use serde::{Deserialize, Serialize};
use sonium_transport::TransportMode;
use std::sync::Arc;

/// Shared state injected by `axum`.
pub type AppState = Arc<ServerState>;

/// Build the full REST + WebSocket router.
///
/// Mount this at `/api`:
/// ```rust,ignore
/// let app = Router::new()
///     .nest("/api", sonium_control::api::router(state.clone()))
///     .fallback(serve_spa);
/// ```
pub fn router(state: AppState) -> Router {
    // Any authenticated user (viewer+)
    let read_routes = Router::new()
        .route("/status", get(get_status))
        .route("/clients", get(get_clients))
        .route("/clients/:id/dsp", get(get_client_dsp))
        .route("/dsp/presets", get(get_dsp_presets))
        .route("/groups", get(get_groups))
        .route("/streams", get(get_streams))
        .route("/media", get(get_media))
        .route("/playbacks", get(get_playbacks))
        .route("/events/ticket", post(post_ws_ticket))
        .layer(middleware::from_fn(require_viewer));

    // Browsers cannot attach Authorization headers to WebSocket upgrades, so
    // they first exchange the JWT for a short-lived, one-use subprotocol ticket.
    let ws_routes = Router::new().route("/events", get(ws_handler));

    // Operator or admin only
    let write_routes = Router::new()
        .route("/clients/:id/volume", patch(patch_volume))
        .route("/clients/:id/latency", patch(patch_latency))
        .route("/clients/:id/dsp", put(put_client_dsp))
        .route("/dsp/presets", post(post_dsp_preset))
        .route("/dsp/presets/:id", delete(delete_dsp_preset))
        .route("/clients/:id/observability", patch(patch_observability))
        .route("/clients/:id/group", patch(patch_client_group))
        .route("/clients/:id/name", patch(patch_client_name))
        .route("/streams/:id/eq", patch(patch_stream_eq))
        .route(
            "/streams/:id/metadata",
            put(put_stream_metadata).delete(delete_stream_metadata),
        )
        .route("/clients/:id", delete(delete_client))
        .route("/groups", post(post_group))
        .route("/groups/:id", delete(delete_group))
        .route("/groups/:id", patch(patch_group))
        .route("/groups/:id/stream", patch(patch_group_stream))
        .route("/media/play", post(post_media_play))
        .route("/media/:id", delete(delete_media))
        .route("/playbacks", post(post_playback))
        .route("/playbacks/:id", delete(delete_playback))
        .route("/playbacks/:id/clients", patch(patch_playback_clients))
        .route("/server/transport", get(get_transport))
        .route("/server/transport", patch(patch_transport))
        .route("/discover/scan", get(get_discover_scan))
        .route("/discover/local-subnet", get(get_discover_local_subnet))
        .route(
            "/announcements",
            get(get_announcements).post(post_announcement),
        )
        .route("/announcements/:id", delete(delete_announcement))
        .route(
            "/announcements/:id/lifecycle",
            post(post_announcement_lifecycle),
        )
        // Intent metadata is bounded separately from Axum's normal JSON
        // limit so an authenticated caller cannot create an oversized queue
        // or control payload.
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn(require_operator));

    Router::new()
        .merge(read_routes)
        .merge(ws_routes)
        .merge(write_routes)
        .with_state(state)
}

// ── Auth middleware ───────────────────────────────────────────────────────

fn extract_token(req: &Request) -> Option<String> {
    req.headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(String::from)
}

async fn require_viewer(
    Extension(auth): Extension<Arc<UserStore>>,
    mut req: Request,
    next: Next,
) -> Response {
    let token = extract_token(&req);
    match token.as_deref().and_then(|t| auth.verify_token(t)) {
        Some(claims) => {
            req.extensions_mut()
                .insert(RawToken(token.expect("token just verified")));
            req.extensions_mut().insert(AuthUser(claims));
            next.run(req).await
        }
        None => (StatusCode::UNAUTHORIZED, "missing or invalid token").into_response(),
    }
}

async fn require_operator(
    Extension(auth): Extension<Arc<UserStore>>,
    mut req: Request,
    next: Next,
) -> Response {
    match extract_token(&req)
        .as_deref()
        .and_then(|t| auth.verify_token(t))
    {
        Some(claims) if matches!(claims.role.as_str(), "admin" | "operator") => {
            req.extensions_mut().insert(AuthUser(claims));
            next.run(req).await
        }
        Some(_) => (StatusCode::FORBIDDEN, "operator or admin role required").into_response(),
        None => (StatusCode::UNAUTHORIZED, "missing or invalid token").into_response(),
    }
}

// ── Status ────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct StatusResponse {
    version: &'static str,
    uptime_s: i64,
    clients: usize,
    groups: usize,
    streams: usize,
}

async fn get_status(State(s): State<AppState>) -> Json<StatusResponse> {
    Json(StatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        uptime_s: s.uptime_secs(),
        clients: s.all_clients().len(),
        groups: s.all_groups().len(),
        streams: s.all_streams().len(),
    })
}

// ── Clients ───────────────────────────────────────────────────────────────

async fn get_clients(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.all_clients())
}

#[derive(Deserialize)]
struct VolumeBody {
    volume: u8,
    muted: bool,
}

async fn patch_volume(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<VolumeBody>,
) -> Response {
    match s.set_volume(&id, body.volume.min(100), body.muted) {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct LatencyBody {
    latency_ms: i32,
}

async fn patch_latency(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<LatencyBody>,
) -> Response {
    if s.set_latency(&id, body.latency_ms) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[derive(Serialize)]
struct ClientDspView {
    #[serde(flatten)]
    dsp: crate::dsp::ClientDsp,
    settings: sonium_protocol::messages::DspSettings,
}

impl From<crate::dsp::ClientDsp> for ClientDspView {
    fn from(dsp: crate::dsp::ClientDsp) -> Self {
        Self {
            settings: (*dsp.settings).clone(),
            dsp,
        }
    }
}

async fn get_client_dsp(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    match s.get_client(&id) {
        Some(client) => Json(ClientDspView::from(client.dsp)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Settings that are left out get their default value.
#[derive(Deserialize)]
struct ClientDspBody {
    enabled: bool,
    #[serde(default)]
    settings: sonium_protocol::messages::DspSettings,
}

async fn put_client_dsp(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ClientDspBody>,
) -> Response {
    if let Err(error) = body.settings.validate() {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    match s.set_client_dsp(&id, body.enabled, body.settings) {
        Some(dsp) => Json(ClientDspView::from(dsp)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_dsp_presets(State(s): State<AppState>) -> Response {
    Json(s.dsp_presets()).into_response()
}

#[derive(Deserialize)]
struct DspPresetBody {
    name: String,
    settings: sonium_protocol::messages::DspSettings,
}

async fn post_dsp_preset(State(s): State<AppState>, Json(body): Json<DspPresetBody>) -> Response {
    match s.save_dsp_preset(&body.name, body.settings) {
        Ok(preset) => Json(preset).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, error).into_response(),
    }
}

async fn delete_dsp_preset(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    if s.delete_dsp_preset(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[derive(Deserialize)]
struct ObservabilityBody {
    enabled: bool,
}

async fn patch_observability(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ObservabilityBody>,
) -> Response {
    if s.set_client_observability(&id, body.enabled) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[derive(Deserialize)]
struct GroupAssignBody {
    group_id: String,
}

async fn patch_client_group(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<GroupAssignBody>,
) -> Response {
    if s.set_client_group(&id, &body.group_id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "client or group not found").into_response()
    }
}

#[derive(Deserialize)]
struct ClientNameBody {
    display_name: Option<String>,
}

async fn patch_client_name(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ClientNameBody>,
) -> Response {
    if s.set_client_name(&id, body.display_name) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[derive(Deserialize)]
struct EqBody {
    bands: Vec<sonium_protocol::messages::EqBand>,
    enabled: bool,
}

async fn patch_stream_eq(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<EqBody>,
) -> Response {
    if s.set_eq(&id, body.bands, body.enabled) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn delete_client(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    if s.delete_client(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "client not found or still connected").into_response()
    }
}

// ── Groups ────────────────────────────────────────────────────────────────

async fn get_groups(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.all_groups())
}

#[derive(Deserialize)]
struct CreateGroupBody {
    name: String,
    stream_id: String,
}

#[derive(Serialize)]
struct CreateGroupResponse {
    id: String,
}

async fn post_group(State(s): State<AppState>, Json(body): Json<CreateGroupBody>) -> Response {
    let Some(name) = group_name(&body.name) else {
        return (StatusCode::BAD_REQUEST, "group name must not be empty").into_response();
    };
    // A group may start without a stream.
    if !body.stream_id.is_empty() && s.stream_status(&body.stream_id).is_none() {
        return (StatusCode::NOT_FOUND, "stream not found").into_response();
    }
    let id = s.create_group(name, body.stream_id);
    (StatusCode::CREATED, Json(CreateGroupResponse { id })).into_response()
}

fn group_name(name: &str) -> Option<&str> {
    Some(name.trim()).filter(|name| !name.is_empty())
}

async fn delete_group(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    if s.delete_group(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "group not found or protected").into_response()
    }
}

#[derive(Deserialize)]
struct RenameGroupBody {
    name: String,
}

async fn patch_group(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<RenameGroupBody>,
) -> Response {
    let Some(name) = group_name(&body.name) else {
        return (StatusCode::BAD_REQUEST, "group name must not be empty").into_response();
    };
    if s.rename_group(&id, name) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "group not found").into_response()
    }
}

#[derive(Deserialize)]
struct StreamAssignBody {
    stream_id: String,
}

async fn patch_group_stream(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<StreamAssignBody>,
) -> Response {
    if s.set_group_stream(&id, &body.stream_id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "group or stream not found").into_response()
    }
}

// ── Discovery ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ScanQuery {
    cidr: String,
    #[serde(default = "default_scan_port")]
    port: u16,
}

fn default_scan_port() -> u16 {
    1710
}

async fn get_discover_scan(Query(q): Query<ScanQuery>) -> Response {
    match crate::discovery::scan_subnet(&q.cidr, q.port, 64).await {
        Some(results) => Json(results).into_response(),
        None => (
            StatusCode::BAD_REQUEST,
            "cidr must be an IPv4 range like 192.168.1.0/24, no larger than /16",
        )
            .into_response(),
    }
}

#[derive(Serialize)]
struct LocalSubnetResponse {
    cidr: Option<String>,
}

async fn get_discover_local_subnet() -> impl IntoResponse {
    Json(LocalSubnetResponse {
        cidr: crate::discovery::local_ipv4_subnet(),
    })
}

// ── Transport ─────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct TransportResponse {
    mode: String,
    server_udp_port: u16,
}

async fn get_transport(State(s): State<AppState>) -> impl IntoResponse {
    Json(TransportResponse {
        mode: s.transport_mode().to_string(),
        server_udp_port: s.server_udp_port(),
    })
}

#[derive(Deserialize)]
struct PatchTransportBody {
    mode: String,
}

async fn patch_transport(
    State(s): State<AppState>,
    Json(body): Json<PatchTransportBody>,
) -> Response {
    let mode = match body.mode.as_str() {
        "tcp" => TransportMode::Tcp,
        "rtp_udp" => TransportMode::RtpUdp,
        "rist" => TransportMode::Rist,
        "quic_dgram" => TransportMode::QuicDgram,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                format!(
                    "unknown transport mode {:?}; valid: tcp, rtp_udp, rist, quic_dgram",
                    body.mode
                ),
            )
                .into_response()
        }
    };
    s.set_transport_mode(mode);
    StatusCode::NO_CONTENT.into_response()
}

// ── Streams ───────────────────────────────────────────────────────────────

async fn get_streams(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.all_streams())
}

async fn put_stream_metadata(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<crate::metadata::MetadataUpdate>,
) -> Response {
    match body.validate(chrono::Utc::now()) {
        Ok(metadata) => stream_metadata_response(s.set_stream_metadata(&id, metadata)),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn delete_stream_metadata(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    stream_metadata_response(s.set_stream_metadata(&id, None))
}

fn stream_metadata_response(found: bool) -> Response {
    if found {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "stream not found").into_response()
    }
}

// ── One-shot media (announcements / TTS / play_media) ────────────────────

async fn get_media(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.all_media())
}

#[derive(Deserialize)]
struct PlayMediaBody {
    url: String,
    #[serde(default)]
    client_ids: Vec<String>,
    #[serde(default)]
    group_ids: Vec<String>,
    /// Optional temporary volume (0–100) for the target clients.
    #[serde(default)]
    volume: Option<u8>,
    /// `duck` (music lowered underneath) or `replace` (music silenced).
    /// Defaults to `[announcements] mode` in the server config.
    #[serde(default)]
    mode: Option<crate::media::AnnouncementMode>,
    /// Music attenuation in dB while ducked (-60..0).
    #[serde(default)]
    duck_db: Option<f32>,
    #[serde(default)]
    attack_ms: Option<u32>,
    #[serde(default)]
    release_ms: Option<u32>,
}

/// Play a URL once on the given clients/groups, then return them to their
/// group streams. Used for announcements and TTS.
async fn post_media_play(State(s): State<AppState>, Json(body): Json<PlayMediaBody>) -> Response {
    if let Err(e) = crate::media::validate_media_url(&body.url) {
        return (StatusCode::BAD_REQUEST, e).into_response();
    }
    if matches!(body.volume, Some(v) if v > 100) {
        return (StatusCode::BAD_REQUEST, "volume must be between 0 and 100").into_response();
    }
    if matches!(body.duck_db, Some(db) if !(-60.0..=0.0).contains(&db)) {
        return (StatusCode::BAD_REQUEST, "duck_db must be between -60 and 0").into_response();
    }
    if matches!(body.attack_ms, Some(ms) if ms > 5_000)
        || matches!(body.release_ms, Some(ms) if ms > 10_000)
    {
        return (
            StatusCode::BAD_REQUEST,
            "attack_ms must be at most 5000 and release_ms at most 10000",
        )
            .into_response();
    }

    let mut client_ids: Vec<String> = Vec::new();
    for cid in &body.client_ids {
        if s.get_client(cid).is_none() {
            return (StatusCode::NOT_FOUND, format!("client not found: {cid}")).into_response();
        }
        if !client_ids.contains(cid) {
            client_ids.push(cid.clone());
        }
    }
    for gid in &body.group_ids {
        let Some(group) = s.get_group(gid) else {
            return (StatusCode::NOT_FOUND, format!("group not found: {gid}")).into_response();
        };
        for cid in group.client_ids {
            if !client_ids.contains(&cid) {
                client_ids.push(cid);
            }
        }
    }
    if client_ids.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "no target clients: pass client_ids and/or non-empty group_ids",
        )
            .into_response();
    }

    let Some(backend) = s.media_backend() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "media playback is not available on this server",
        )
            .into_response();
    };
    let (respond_to, response) = tokio::sync::oneshot::channel();
    let request = crate::media::PlayMediaRequest {
        url: body.url.trim().to_owned(),
        client_ids,
        volume: body.volume,
        mode: body.mode,
        duck_db: body.duck_db,
        attack_ms: body.attack_ms,
        release_ms: body.release_ms,
        respond_to,
    };
    if backend.send(request).await.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "media worker is not running",
        )
            .into_response();
    }
    match tokio::time::timeout(std::time::Duration::from_secs(10), response).await {
        Ok(Ok(Ok(session))) => (StatusCode::ACCEPTED, Json(session)).into_response(),
        Ok(Ok(Err(e))) => (StatusCode::UNPROCESSABLE_ENTITY, e).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "media worker did not respond",
        )
            .into_response(),
    }
}

/// Stop a media playback; its clients return to their group streams.
async fn delete_media(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    if s.end_media(&id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "media not found").into_response()
    }
}

// ── Playbacks (music of another application) ──────────────────────────────

async fn get_playbacks(State(s): State<AppState>) -> impl IntoResponse {
    Json(s.all_playbacks())
}

#[derive(Deserialize)]
struct PlaybackBody {
    url: String,
    client_ids: Vec<String>,
    /// Shown as the source of these speakers.
    #[serde(default)]
    name: Option<String>,
}

/// Play the audio at a URL on some speakers until it ends, instead of what
/// their zone plays. Announcements still play on top of it.
async fn post_playback(State(s): State<AppState>, Json(body): Json<PlaybackBody>) -> Response {
    const MAX_NAME_CHARS: usize = 64;
    if let Err(e) = crate::media::validate_media_url(&body.url) {
        return (StatusCode::BAD_REQUEST, e).into_response();
    }
    let name = body.name.as_deref().unwrap_or_default().trim();
    if name.chars().count() > MAX_NAME_CHARS {
        let message = format!("name must be at most {MAX_NAME_CHARS} characters long");
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    if body.client_ids.is_empty() {
        return (StatusCode::BAD_REQUEST, "client_ids is required").into_response();
    }
    if let Some(response) = unknown_client(&s, &body.client_ids) {
        return response;
    }
    let mut client_ids: Vec<String> = Vec::new();
    for client_id in body.client_ids {
        if !client_ids.contains(&client_id) {
            client_ids.push(client_id);
        }
    }

    let Some(backend) = s.playback_backend() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "playback is not available on this server",
        )
            .into_response();
    };
    let (respond_to, response) = tokio::sync::oneshot::channel();
    let request = crate::playback::PlaybackRequest {
        url: body.url.trim().to_owned(),
        name: if name.is_empty() { "Playback" } else { name }.to_owned(),
        client_ids,
        respond_to,
    };
    if backend.send(request).await.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "playback worker is not running",
        )
            .into_response();
    }
    match response.await {
        Ok(Ok(playback)) => (StatusCode::ACCEPTED, Json(playback)).into_response(),
        Ok(Err(e)) => (StatusCode::UNPROCESSABLE_ENTITY, e).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "playback worker did not respond",
        )
            .into_response(),
    }
}

fn unknown_client(s: &AppState, client_ids: &[String]) -> Option<Response> {
    let unknown = client_ids.iter().find(|id| s.get_client(id).is_none())?;
    Some(
        (
            StatusCode::NOT_FOUND,
            format!("client not found: {unknown}"),
        )
            .into_response(),
    )
}

#[derive(Deserialize)]
struct PlaybackClientsBody {
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

/// Add or remove speakers while the others keep playing.
async fn patch_playback_clients(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PlaybackClientsBody>,
) -> Response {
    if let Some(response) = unknown_client(&s, &body.add) {
        return response;
    }
    if s.update_playback_clients(&id, &body.add, &body.remove) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "playback not found").into_response()
    }
}

/// Stop a playback; its speakers return to what their zone plays.
async fn delete_playback(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    if s.end_playback(&id, None) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "playback not found").into_response()
    }
}

// ── WebSocket events ──────────────────────────────────────────────────────
// ── Announcements ────────────────────────────────────────────────────────

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn announcement_error(error: AnnouncementError) -> Response {
    let status = match error {
        AnnouncementError::NotFound(_) => StatusCode::NOT_FOUND,
        AnnouncementError::QueueDepthExceeded(_) | AnnouncementError::QueueDurationExceeded(_) => {
            StatusCode::TOO_MANY_REQUESTS
        }
        AnnouncementError::IdempotencyConflict | AnnouncementError::InvalidLifecycle => {
            StatusCode::CONFLICT
        }
        _ => StatusCode::BAD_REQUEST,
    };
    (status, error.to_string()).into_response()
}

async fn get_announcements(State(s): State<AppState>) -> impl IntoResponse {
    s.expire_announcements(now_ms());
    Json(s.all_announcements())
}

async fn post_announcement(
    State(s): State<AppState>,
    Json(intent): Json<AnnouncementIntent>,
) -> Response {
    s.expire_announcements(now_ms());
    match s.admit_announcement(intent, now_ms()) {
        Ok(admission) => {
            let status = if admission.duplicate {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(admission)).into_response()
        }
        Err(error) => announcement_error(error),
    }
}

async fn delete_announcement(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    s.expire_announcements(now_ms());
    match s.cancel_announcement(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => announcement_error(error),
    }
}

#[derive(Deserialize)]
struct AnnouncementLifecycleBody {
    group_id: String,
    lifecycle: AnnouncementLifecycle,
}

async fn post_announcement_lifecycle(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AnnouncementLifecycleBody>,
) -> Response {
    s.expire_announcements(now_ms());
    match s.acknowledge_announcement(&id, &body.group_id, body.lifecycle) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => announcement_error(error),
    }
}

// ── WebSocket events ──────────────────────────────────────────────────────

#[derive(Serialize)]
struct WsTicketResponse {
    ticket: String,
}

async fn post_ws_ticket(
    Extension(auth): Extension<Arc<UserStore>>,
    Extension(raw): Extension<RawToken>,
) -> Response {
    match auth.issue_ws_ticket(&raw.0) {
        Ok(ticket) => (StatusCode::CREATED, Json(WsTicketResponse { ticket })).into_response(),
        Err(WsTicketIssueError::InvalidToken) => {
            (StatusCode::UNAUTHORIZED, "invalid or expired token").into_response()
        }
        Err(WsTicketIssueError::CapacityExceeded) => (
            StatusCode::TOO_MANY_REQUESTS,
            "WebSocket ticket capacity reached; retry shortly",
        )
            .into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(s): State<AppState>,
    Extension(auth): Extension<Arc<UserStore>>,
    headers: HeaderMap,
) -> Response {
    let Some(ticket) = headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let mut protocols = value.split(',').map(str::trim);
            let ticket = protocols.next()?;
            (protocols.next().is_none() && !ticket.is_empty()).then_some(ticket)
        })
        .map(str::to_owned)
    else {
        return (StatusCode::UNAUTHORIZED, "missing WebSocket ticket").into_response();
    };
    let Some(admitted) = auth.consume_ws_ticket(&ticket) else {
        return (
            StatusCode::UNAUTHORIZED,
            "invalid or expired WebSocket ticket",
        )
            .into_response();
    };

    ws.protocols([ticket])
        .on_upgrade(move |socket| handle_ws(socket, s, auth, admitted))
}

/// What a browser may ask for over the WebSocket.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsRequest {
    /// Send the levels of the speaker processing of this client, or of none.
    WatchDsp { client_id: Option<String> },
}

async fn handle_ws(
    mut socket: axum::extract::ws::WebSocket,
    state: AppState,
    auth: Arc<UserStore>,
    admitted: crate::auth::WsTicketClaims,
) {
    use axum::extract::ws::Message as WsMsg;
    use tokio::time::Duration;

    let mut rx = state.events().subscribe();
    let mut session_check = tokio::time::interval(Duration::from_secs(1));
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut watch: Option<crate::meters::MeterWatch> = None;
    // Levels of audio that is not heard yet.
    let mut readings = std::collections::VecDeque::<crate::meters::Reading>::new();

    loop {
        let due = readings.front().map(|reading| reading.due);
        tokio::select! {
            _ = session_check.tick() => {
                if !auth.verify_ws_ticket_claims(&admitted) {
                    let _ = socket.close().await;
                    break;
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        if !auth.verify_ws_ticket_claims(&admitted) {
                            let _ = socket.close().await;
                            break;
                        }
                        if let Ok(json) = serde_json::to_string(&ev) {
                            if socket.send(WsMsg::Text(json)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        // It would show outdated state from here on. Clients
                        // reload everything when they reconnect.
                        tracing::warn!("WS client lagged, dropped {n} events; closing");
                        let _ = socket.close().await;
                        break;
                    }
                    Err(_) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    None => break,
                    Some(Ok(WsMsg::Text(text))) => {
                        if let Ok(WsRequest::WatchDsp { client_id }) = serde_json::from_str(&text) {
                            readings.clear();
                            watch = client_id.map(|id| state.meters().watch(&id));
                        }
                    }
                    Some(_) => {}
                }
            }
            reading = async { watch.as_mut().unwrap().next().await }, if watch.is_some() => {
                // More than any buffer holds.
                if readings.len() < 512 {
                    readings.push_back(reading);
                }
            }
            () = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                if let Some(reading) = readings.pop_front() {
                    if socket.send(WsMsg::Text(reading.json.to_string())).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}
