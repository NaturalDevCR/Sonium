use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use sonium_control::auth::Role;
use sonium_control::backup::{BackupStore, Start};
use sonium_control::{backup_api, config_api, UserStore};
use tempfile::{tempdir, TempDir};
use tower::ServiceExt;

struct Api {
    dir: TempDir,
    router: Router,
    admin: String,
    operator: String,
}

impl Api {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let auth = UserStore::load_or_init(dir.path(), Some("admin-password".into())).unwrap();
        auth.create_user("op", "operator-password", Role::Operator)
            .unwrap()
            .unwrap();
        let token = |name: &str, password: &str| {
            let user = auth.authenticate(name, password).unwrap();
            auth.create_token(&user, 1)
        };
        let (admin, operator) = (
            token("admin", "admin-password"),
            token("op", "operator-password"),
        );
        std::fs::write(dir.path().join("sonium.toml"), "[server]\n").unwrap();
        let store = Arc::new(BackupStore::new(&dir.path().join("sonium.toml")));
        let router = backup_api::router(store.clone(), auth.clone()).merge(config_api::router(
            config_api::ConfigApiState {
                backups: store,
                auth,
                reload_tx: None,
            },
        ));
        Self {
            dir,
            router,
            admin,
            operator,
        }
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> (StatusCode, Vec<u8>) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, body.to_vec())
    }

    async fn json(&self, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
        let (status, body) = self.call(&self.admin, method, path, body).await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn only_administrators_reach_backups() {
    let api = Api::new();
    for (method, path) in [
        ("GET", "/backups"),
        ("POST", "/backups"),
        ("POST", "/backups/import"),
        ("GET", "/backups/x"),
        ("GET", "/backups/x/preview"),
        ("POST", "/backups/x/restore"),
        ("DELETE", "/backups/x"),
        ("DELETE", "/backups/restore"),
    ] {
        let (status, _) = api.call(&api.operator, method, path, "{}").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        let (status, _) = api.call("nonsense", method, path, "{}").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
}

#[tokio::test]
async fn a_backup_goes_through_its_whole_life() {
    let api = Api::new();
    let (status, created) = api.json("POST", "/backups", "").await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["id"].as_str().unwrap();

    let (_, list) = api.json("GET", "/backups", "").await;
    assert_eq!(list["backups"][0]["id"], id);
    assert_eq!(list["backups"][0]["reason"], "manual");
    assert_eq!(
        (&list["pending"], &list["last"]),
        (&Value::Null, &Value::Null)
    );

    // Changing the configuration leaves another one.
    let (status, _) = api
        .json("PUT", "/config/raw", "[server]\ncontrol_port = 1800\n")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = api.json("GET", "/backups", "").await;
    assert_eq!(list["backups"][0]["reason"], "before_change");

    let (_, preview) = api.json("GET", &format!("/backups/{id}/preview"), "").await;
    assert_eq!(preview[0]["part"], "config");
    assert_eq!(preview[0]["changes"][0]["name"], "server.control_port");

    let restore = format!("/backups/{id}/restore");
    let (status, _) = api
        .json("POST", &restore, &json!({"parts": ["config"]}).to_string())
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, list) = api.json("GET", "/backups", "").await;
    assert_eq!(list["pending"]["id"], id);
    let (status, _) = api.json("DELETE", "/backups/restore", "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let store = BackupStore::new(&api.dir.path().join("sonium.toml"));
    assert_eq!(store.begin_start(), Start::Normal);

    let (status, _) = api.json("DELETE", &format!("/backups/{id}"), "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.json("DELETE", &format!("/backups/{id}"), "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_download_can_be_uploaded_again() {
    let api = Api::new();
    let (_, created) = api.json("POST", "/backups", "").await;
    let path = format!("/backups/{}", created["id"].as_str().unwrap());
    let (_, without) = api.json("GET", &path, "").await;
    assert!(without["users"].is_null());
    let (_, with) = api.json("GET", &format!("{path}?users=true"), "").await;
    assert!(with["users"]["users"].is_array());

    let (status, imported) = api.json("POST", "/backups/import", &with.to_string()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(imported["reason"], "imported");
    // A server with many speakers has a file larger than what is accepted elsewhere.
    let mut large = with.clone();
    large["config"] = json!(format!("# {}\n", "x".repeat(3 << 20)));
    let (status, _) = api
        .json("POST", "/backups/import", &large.to_string())
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = api.json("POST", "/backups/import", "{}").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
