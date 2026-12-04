//! REST handlers for reading and writing `sonium.toml`.
//!
//! Routes (admin-only):
//!   GET  /api/config/raw   — return current TOML as text
//!   PUT  /api/config/raw   — write new TOML (validates before saving)
//!   GET  /api/config/profiles — list available operating profiles
//!   POST /api/config/profiles/preview — inspect a staged profile without saving

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use serde::Serialize;
use sonium_common::config::ServerConfig;
use tokio::sync::{mpsc, oneshot};

use crate::auth::{Claims, UserStore};
use crate::auth_api::AuthUser;
use crate::ServerState;

#[path = "profile_api.rs"]
mod profiles;
pub use profiles::ProfileValues;

#[derive(Clone)]
pub struct ConfigApiState {
    pub config_path: PathBuf,
    pub auth: Arc<UserStore>,
    pub reload_tx: Option<mpsc::Sender<ReloadRequest>>,
    pub server: Option<Arc<ServerState>>,
    pub running_profile: Option<ProfileValues>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigReloadReport {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub restarted: Vec<String>,
    pub unchanged: Vec<String>,
    pub restart_required: Vec<String>,
}

pub struct ReloadRequest {
    pub respond_to: oneshot::Sender<Result<ConfigReloadReport, String>>,
}

pub fn router(state: ConfigApiState) -> Router {
    Router::new()
        .route("/config/raw", get(get_config_raw).put(put_config_raw))
        .route("/config/validate", post(post_config_validate))
        .route("/config/reload", post(post_config_reload))
        .route("/config/profiles", get(profiles::get_catalog))
        .route("/config/profiles/preview", post(profiles::post_preview))
        .route("/config/profiles/document", post(profiles::post_document))
        .layer(middleware::from_fn_with_state(
            state.auth.clone(),
            require_admin_auth,
        ))
        .with_state(state)
}

async fn require_admin_auth(
    State(store): State<Arc<UserStore>>,
    mut req: Request,
    next: Next,
) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));

    let claims: Option<Claims> = token.and_then(|t| store.verify_token(t));
    match claims {
        Some(c) if c.role == "admin" => {
            req.extensions_mut().insert(AuthUser(c));
            next.run(req).await
        }
        Some(_) => (StatusCode::FORBIDDEN, "admin role required").into_response(),
        None => (StatusCode::UNAUTHORIZED, "missing or invalid token").into_response(),
    }
}

async fn post_config_validate(body: String) -> Response {
    match validate_config_body(&body) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

fn validate_config_body(body: &str) -> Result<ServerConfig, Box<Response>> {
    ServerConfig::parse(body).map_err(|error| {
        tracing::warn!("Config validation failed: {error}");
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("config error: {error:#}"),
        )
            .into_response()
            .into()
    })
}

async fn get_config_raw(State(s): State<ConfigApiState>) -> Response {
    match std::fs::read_to_string(&s.config_path) {
        Ok(content) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            content,
        )
            .into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            "no config file found (server is using defaults)",
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn put_config_raw(State(s): State<ConfigApiState>, body: String) -> Response {
    let config = match validate_config_body(&body) {
        Ok(config) => config,
        Err(response) => return *response,
    };
    match tokio::task::spawn_blocking(move || {
        crate::config_transition::save(&s.config_path, &body, &config)
    })
    .await
    {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn post_config_reload(State(s): State<ConfigApiState>) -> Response {
    let Some(tx) = &s.reload_tx else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "config hot reload is disabled; restart Sonium server to apply changes",
        )
            .into_response();
    };

    let (respond_to, response) = oneshot::channel();
    if tx.send(ReloadRequest { respond_to }).await.is_err() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "config reload worker is not running",
        )
            .into_response();
    }

    match response.await {
        Ok(Ok(report)) => axum::Json(report).into_response(),
        Ok(Err(e)) => (StatusCode::UNPROCESSABLE_ENTITY, e).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "config reload worker dropped response",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use serde_json::{json, Value};
    use tempfile::tempdir;
    use tower::ServiceExt;

    #[tokio::test]
    async fn profile_preview_is_admin_only_and_keeps_the_saved_config() {
        let directory = tempdir().unwrap();
        let config_path = directory.path().join("sonium.toml");
        let original = "[server.audio]\nbuffer_ms = 650\n";
        std::fs::write(&config_path, original).unwrap();
        let auth =
            UserStore::load_or_init(directory.path(), Some("admin-password".into())).unwrap();
        let admin = auth.authenticate("admin", "admin-password").unwrap();
        let admin_token = auth.create_token(&admin, 1);
        auth.create_user("viewer", "viewer-password", crate::auth::Role::Viewer)
            .unwrap();
        let viewer = auth.authenticate("viewer", "viewer-password").unwrap();
        let viewer_token = auth.create_token(&viewer, 1);
        let app = router(ConfigApiState {
            config_path: config_path.clone(),
            auth,
            reload_tx: None,
            server: None,
            running_profile: None,
        });

        let request =
            |token: &str| {
                Request::post("/config/profiles/preview")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({
                    "config": original,
                    "profile": {"name": "multiroom", "version": 1, "allow_experimental": false}
                }).to_string()))
                .unwrap()
            };
        let denied = app.clone().oneshot(request(&viewer_token)).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let response = app.clone().oneshot(request(&admin_token)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let preview: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64_000).await.unwrap()).unwrap();
        assert_eq!(preview["valid"], true);
        assert_eq!(preview["values"]["clock_mode"], "native");
        assert_eq!(preview["values"]["buffer_ms"], 650);
        assert_eq!(preview["selection"]["name"], "multiroom");
        assert!(preview["overrides"]
            .as_array()
            .unwrap()
            .contains(&json!("server.audio.buffer_ms")));
        assert!(preview["draft"].as_str().unwrap().contains("multiroom"));
        assert_eq!(std::fs::read_to_string(config_path).unwrap(), original);

        let response = app
            .oneshot(
                Request::get("/config/profiles")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let catalog: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64_000).await.unwrap()).unwrap();
        assert_eq!(catalog["version"], 1);
        assert_eq!(catalog["profiles"].as_array().unwrap().len(), 6);
        assert_eq!(catalog["running"], Value::Null);
    }

    #[tokio::test]
    async fn config_validation_endpoint_rejects_semantically_invalid_config() {
        let response = post_config_validate("[server]\nstream_port = 0\n".into()).await;

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn config_update_does_not_persist_semantically_invalid_config() {
        let directory = tempdir().expect("create test directory");
        let config_path = directory.path().join("sonium.toml");
        let auth = UserStore::load_or_init(directory.path(), Some("admin-password".into()))
            .expect("create test auth store");
        let state = ConfigApiState {
            config_path: config_path.clone(),
            auth,
            reload_tx: None,
            server: None,
            running_profile: None,
        };

        let response = put_config_raw(State(state), "[server]\nstream_port = 0\n".into()).await;

        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            !config_path.exists(),
            "an invalid config must not be written"
        );
    }
}
