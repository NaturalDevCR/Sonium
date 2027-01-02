use axum::{
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use rust_embed::RustEmbed;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::info;

use crate::metrics;
use sonium_control::backup::BackupStore;
use sonium_control::diagnostics_api::DiagnosticsState;
use sonium_control::{
    api, auth_api, backup_api, config_api, diagnostics_api, system_api, ServerState, UserStore,
};

/// Embedded web UI — built from `web/dist/` at compile time.
#[derive(RustEmbed)]
#[folder = "../web/dist/"]
struct WebAssets;

pub async fn run(
    state: Arc<ServerState>,
    auth: Arc<UserStore>,
    backups: Arc<BackupStore>,
    loaded_config: Option<String>,
    reload_tx: Option<mpsc::Sender<config_api::ReloadRequest>>,
    listener: tokio::net::TcpListener,
) -> anyhow::Result<()> {
    let config_state = config_api::ConfigApiState {
        backups: backups.clone(),
        auth: auth.clone(),
        reload_tx,
    };

    let app = Router::new()
        .nest("/api", api::router(state.clone()))
        .nest("/api", auth_api::router(auth.clone()))
        .nest("/api", config_api::router(config_state))
        .nest("/api", backup_api::router(backups.clone(), auth.clone()))
        .nest(
            "/api",
            diagnostics_api::router(
                DiagnosticsState {
                    state,
                    backups,
                    loaded_config,
                },
                auth.clone(),
            ),
        )
        .nest("/api", system_api::router(auth.clone()))
        .route("/health", get(|| async { "ok" }))
        .route("/metrics", get(metrics_handler))
        .fallback(spa_handler)
        // Make UserStore available as Extension to all nested routers,
        // including the api::router middleware that guards read/write endpoints.
        .layer(axum::Extension(auth));

    info!("Control API + Web UI on http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn metrics_handler() -> Response {
    let body = metrics::gather();
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

async fn spa_handler(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "API route not found").into_response();
    }
    let path = if path.is_empty() { "index.html" } else { path };

    // Everything under assets/ has a content hash in its name.
    let hashed = path.starts_with("assets/");
    let (name, file) = match WebAssets::get(path) {
        Some(file) => (path, file),
        // A file of another version: answering with the page below would make
        // the browser cache it as a script.
        None if hashed => return (StatusCode::NOT_FOUND, "asset not found").into_response(),
        // SPA fallback — Vue Router handles client-side routing.
        None => match WebAssets::get("index.html") {
            Some(index) => ("index.html", index),
            None => return (StatusCode::NOT_FOUND, "index.html not found").into_response(),
        },
    };
    let mime = mime_guess::from_path(name)
        .first_or_octet_stream()
        .to_string();
    let cache = if hashed {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, cache.to_owned()),
        ],
        file.data,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pages_fall_back_to_the_app_but_missing_assets_do_not() {
        let missing = spa_handler(Uri::from_static("/assets/old-build.js")).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let page = spa_handler(Uri::from_static("/admin/streams")).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(page.headers()[header::CONTENT_TYPE], "text/html");
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-cache");
    }
}
