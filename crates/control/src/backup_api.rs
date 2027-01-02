//! REST handlers for backups (admin-only).
//!
//!   GET    /backups               — all backups, a requested restore and the last one
//!   POST   /backups               — make one now
//!   POST   /backups/import        — add a downloaded file
//!   GET    /backups/:id           — download; `?users=true` includes the accounts
//!   GET    /backups/:id/preview   — what restoring would change
//!   POST   /backups/:id/restore   — restore `parts` at the next start
//!   DELETE /backups/restore       — do not restore after all
//!   DELETE /backups/:id

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, StatusCode},
    middleware,
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};

use crate::auth::UserStore;
use crate::auth_api::require_admin_auth;
use crate::backup::{BackupError, BackupInfo, BackupStore, Part, Reason, RestoreStatus};

const MAX_IMPORT_BYTES: usize = 16 << 20;

type Store = State<Arc<BackupStore>>;

pub fn router(backups: Arc<BackupStore>, auth: Arc<UserStore>) -> Router {
    Router::new()
        .route("/backups", get(list).post(create))
        .route(
            "/backups/import",
            post(import).layer(DefaultBodyLimit::max(MAX_IMPORT_BYTES)),
        )
        .route("/backups/restore", delete(cancel))
        .route("/backups/:id", get(download).delete(remove))
        .route("/backups/:id/preview", get(preview))
        .route("/backups/:id/restore", post(restore))
        .layer(middleware::from_fn_with_state(auth, require_admin_auth))
        .with_state(backups)
}

impl IntoResponse for BackupError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, self.to_string()).into_response()
    }
}

pub(crate) type Refusal = (StatusCode, String);

/// Disks may be slow, and this thread also sends audio.
pub(crate) async fn blocking<T: Send + 'static>(
    backups: &Arc<BackupStore>,
    work: impl FnOnce(&BackupStore) -> T + Send + 'static,
) -> Result<T, Refusal> {
    let backups = backups.clone();
    tokio::task::spawn_blocking(move || work(&backups))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Serialize)]
struct Overview {
    backups: Vec<BackupInfo>,
    #[serde(flatten)]
    restore: RestoreStatus,
}

async fn list(State(backups): Store) -> Result<Response, Refusal> {
    let overview = blocking(&backups, |store| Overview {
        backups: store.list(),
        restore: store.restore_status(),
    });
    Ok(Json(overview.await?).into_response())
}

async fn create(State(backups): Store) -> Result<Response, Refusal> {
    let info = blocking(&backups, |store| store.create(Reason::Manual)).await?;
    Ok(info
        .map(|info| (StatusCode::CREATED, Json(info)))
        .into_response())
}

async fn import(State(backups): Store, body: Bytes) -> Result<Response, Refusal> {
    let info = blocking(&backups, move |store| store.import(&body)).await?;
    Ok(info
        .map(|info| (StatusCode::CREATED, Json(info)))
        .into_response())
}

#[derive(Deserialize)]
struct DownloadQuery {
    #[serde(default)]
    users: bool,
}

async fn download(
    State(backups): Store,
    Path(id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> Result<Response, Refusal> {
    let name = format!("attachment; filename=\"sonium-backup-{id}.json\"");
    let file = blocking(&backups, move |store| store.export(&id, query.users)).await?;
    Ok(file
        .map(|file| {
            let headers = [
                (header::CONTENT_TYPE, "application/json".to_owned()),
                (header::CONTENT_DISPOSITION, name),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ];
            (headers, file)
        })
        .into_response())
}

async fn preview(State(backups): Store, Path(id): Path<String>) -> Result<Response, Refusal> {
    let preview = blocking(&backups, move |store| store.preview(&id)).await?;
    Ok(preview.map(Json).into_response())
}

#[derive(Deserialize)]
struct RestoreBody {
    parts: Vec<Part>,
}

async fn restore(
    State(backups): Store,
    Path(id): Path<String>,
    Json(body): Json<RestoreBody>,
) -> Result<Response, Refusal> {
    let result = blocking(&backups, move |store| {
        store.request_restore(&id, &body.parts)
    });
    Ok(result.await?.map(|()| StatusCode::ACCEPTED).into_response())
}

async fn cancel(State(backups): Store) -> Result<Response, Refusal> {
    let result = blocking(&backups, BackupStore::cancel_restore).await?;
    Ok(result.map(|()| StatusCode::NO_CONTENT).into_response())
}

async fn remove(State(backups): Store, Path(id): Path<String>) -> Result<Response, Refusal> {
    let result = blocking(&backups, move |store| store.delete(&id)).await?;
    Ok(result.map(|()| StatusCode::NO_CONTENT).into_response())
}
