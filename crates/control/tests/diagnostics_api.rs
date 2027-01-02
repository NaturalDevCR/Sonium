use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use sonium_control::auth::Role;
use sonium_control::backup::BackupStore;
use sonium_control::media::{AnnouncementMode, MediaSession, CLICKS};
use sonium_control::{diagnostics_api, EventBus, ServerState, UserStore};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

const CONFIG: &str = "[server]\ncontrol_port = 1711\n\n[[streams]]\nid = \"music\"\nsource = \"pipe:///no/librespot?-p&hunter22\"\n";

struct Api {
    dir: TempDir,
    state: Arc<ServerState>,
    router: Router,
    admin: String,
    operator: String,
}

fn api() -> Api {
    let dir = tempdir().unwrap();
    let auth = UserStore::load_or_init(dir.path(), Some("admin-password".into())).unwrap();
    auth.create_user("op", "operator-password", Role::Operator)
        .unwrap()
        .unwrap();
    let token = |name: &str, password: &str| {
        auth.create_token(&auth.authenticate(name, password).unwrap(), 1)
    };
    let (admin, operator) = (
        token("admin", "admin-password"),
        token("op", "operator-password"),
    );
    let config = dir.path().join("sonium.toml");
    std::fs::write(&config, CONFIG).unwrap();
    let state = Arc::new(ServerState::new(
        Arc::new(EventBus::new()),
        None,
        vec![],
        vec![],
    ));
    state.register_stream(
        "music",
        None,
        "flac",
        "48000:16:2",
        "pipe:///no/librespot?-p&hunter22",
        1000,
        false,
        20,
        false,
        None,
        false,
    );
    for id in ["a", "b"] {
        let addr = "192.168.7.7:5000".parse().unwrap();
        state.client_connected(
            id,
            format!("pi-{id}"),
            "Sonium",
            "linux",
            "aarch64",
            addr,
            2,
        );
    }
    let router = diagnostics_api::router(
        diagnostics_api::DiagnosticsState {
            state: state.clone(),
            backups: Arc::new(BackupStore::new(&config)),
            loaded_config: Some(CONFIG.into()),
        },
        auth,
    );
    Api {
        dir,
        state,
        router,
        admin,
        operator,
    }
}

impl Api {
    async fn call(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn codes(&self) -> Vec<String> {
        let (status, body) = self
            .call(&self.admin, "GET", "/diagnostics", Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        let findings = body["findings"].as_array().unwrap().iter();
        findings
            .map(|f| f["code"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[tokio::test]
async fn only_administrators_reach_diagnostics() {
    let api = api();
    for (method, path) in [
        ("GET", "/diagnostics"),
        ("GET", "/diagnostics/zones/default"),
        ("GET", "/diagnostics/report"),
        ("POST", "/diagnostics/clicks"),
    ] {
        let (status, _) = api
            .call(&api.operator, method, path, json!({"client_ids": []}))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn a_changed_configuration_waits_for_a_restart() {
    let api = api();
    assert_eq!(
        api.codes().await,
        ["source_program_missing", "zone_without_source"]
    );
    let path = api.dir.path().join("sonium.toml");
    std::fs::write(&path, format!("# only a comment\n{CONFIG}")).unwrap();
    assert!(!api.codes().await.contains(&"restart_pending".to_owned()));
    std::fs::write(&path, CONFIG.replace("1711", "1811")).unwrap();
    assert!(api.codes().await.contains(&"restart_pending".to_owned()));
}

#[tokio::test]
async fn a_zone_can_be_checked_on_its_own() {
    let api = api();
    let path = "/diagnostics/zones/default?seconds=60";
    let (_, zone) = api.call(&api.admin, "GET", path, Value::Null).await;
    assert_eq!(zone["speakers"].as_array().unwrap().len(), 2);
    assert_eq!(zone["findings"][0]["code"], "zone_without_source");
    let (status, _) = api
        .call(&api.admin, "GET", "/diagnostics/zones/nowhere", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn clicks_play_on_the_chosen_speakers() {
    let api = api();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    api.state.set_media_backend(tx);
    tokio::spawn(async move {
        while let Some(request) = rx.recv().await {
            assert_eq!(request.url, CLICKS);
            assert_eq!(request.mode, Some(AnnouncementMode::Replace));
            let session = MediaSession {
                id: "media-1".into(),
                url: request.url,
                client_ids: request.client_ids,
                volume: request.volume,
                mode: AnnouncementMode::Replace,
                started_at: chrono::Utc::now(),
            };
            let _ = request.respond_to.send(Ok(session));
        }
    });
    let clicks = |body| api.call(&api.admin, "POST", "/diagnostics/clicks", body);

    let (status, session) = clicks(json!({"client_ids": ["a"]})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(session["client_ids"], json!(["a"]));
    let (status, _) = clicks(json!({"client_ids": ["nobody"]})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = clicks(json!({"client_ids": []})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    api.state.client_disconnected("b");
    let (status, _) = clicks(json!({"client_ids": ["b"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_report_says_everything_but_secrets() {
    let api = api();
    api.state
        .note_source_error("music", "bad credentials hunter22");
    let (status, report) = api
        .call(&api.admin, "GET", "/diagnostics/report", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    let text = report.to_string();
    assert!(text.contains("librespot") && text.contains("aarch64"));
    assert!(text.contains("source_program_missing"));
    for secret in ["hunter22", "192.168.7.7", "argon2", "jwt"] {
        assert!(!text.contains(secret), "the report contains {secret}");
    }
    // A configuration with an error is when a report matters most.
    std::fs::write(
        api.dir.path().join("sonium.toml"),
        "[server\npassword = \"hunter22\"",
    )
    .unwrap();
    let (_, report) = api
        .call(&api.admin, "GET", "/diagnostics/report", Value::Null)
        .await;
    assert!(report["config_error"].is_string());
    assert!(!report.to_string().contains("hunter22"));
}
