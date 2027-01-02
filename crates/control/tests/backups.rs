//! Backups as the files of a server see them: a directory with `sonium.toml`,
//! `sonium-state.json` and `users.json`.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sonium_control::auth::Role;
use sonium_control::backup::{BackupError, BackupStore, Outcome, Part, Reason, Start};
use sonium_control::UserStore;
use tempfile::{tempdir, TempDir};

const CONFIG: &str = "# my house\n[server]\ncontrol_port = 1711\n\n[[streams]]\nid = \"radio\"\nsource = \"pipe:///usr/bin/radio?secret\"\n";

fn speaker(id: &str, volume: u8, group: &str) -> Value {
    json!({
        "id": id, "hostname": id, "display_name": null, "volume": volume, "muted": false,
        "latency_ms": 0, "group_id": group, "last_seen": "2026-01-01T00:00:00Z",
    })
}

fn state(groups: &[(&str, &str)], clients: Vec<Value>) -> Value {
    let groups: Vec<Value> = groups
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name, "stream_id": "radio"}))
        .collect();
    json!({"version": 1, "groups": groups, "clients": clients, "streams": []})
}

struct Server {
    dir: TempDir,
    store: BackupStore,
}

impl Server {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        UserStore::load_or_init(dir.path(), Some("first-password".into())).unwrap();
        let store = BackupStore::new(&dir.path().join("sonium.toml"));
        let server = Self { dir, store };
        server.write("sonium.toml", CONFIG);
        server.write_state(state(
            &[("default", "Default"), ("kitchen", "Kitchen")],
            vec![speaker("a", 40, "kitchen")],
        ));
        server
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.path(name), content).unwrap();
    }

    fn write_state(&self, state: Value) {
        self.write("sonium-state.json", &state.to_string());
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn state(&self) -> Value {
        serde_json::from_str(&self.read("sonium-state.json")).unwrap()
    }

    /// As the next start of the server does it.
    fn start(&self) -> Start {
        BackupStore::new(&self.path("sonium.toml")).begin_start()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn users(dir: &Path) -> std::sync::Arc<UserStore> {
    UserStore::load_or_init(dir, None).unwrap()
}

#[test]
fn a_restored_backup_brings_everything_back() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    assert_eq!((backup.zones, backup.speakers), (Some(2), Some(1)));

    server.write("sonium.toml", "[server]\ncontrol_port = 9999\n");
    server.write_state(state(&[("default", "Default")], vec![]));
    let store = users(server.dir.path());
    store
        .create_user("new", "new-password", Role::Viewer)
        .unwrap();
    drop(store);

    server
        .store
        .request_restore(&backup.id, &Part::ALL)
        .unwrap();
    // Nothing happens while the server runs: it would overwrite the files.
    assert!(server.read("sonium.toml").contains("9999"));

    assert_eq!(server.start(), Start::Trial);
    assert_eq!(server.read("sonium.toml"), CONFIG);
    assert_eq!(server.state()["groups"].as_array().unwrap().len(), 2);
    assert_eq!(server.state()["clients"][0]["volume"], 40);
    let store = users(server.dir.path());
    assert!(store.authenticate("admin", "first-password").is_some());
    assert!(store.authenticate("new", "new-password").is_none());

    server.store.confirm_start();
    let status = server.store.restore_status();
    assert!(status.pending.is_none());
    assert_eq!(status.last.unwrap().outcome, Outcome::Restored);
    assert_eq!(server.start(), Start::Normal);
}

#[test]
fn a_start_that_fails_with_the_backup_returns_to_the_previous_files() {
    for crashed in [false, true] {
        let server = Server::new();
        let backup = server.store.create(Reason::Manual).unwrap();
        server.write("sonium.toml", "[server]\ncontrol_port = 9999\n");
        server.write_state(state(&[("default", "Now")], vec![]));
        let before = (
            server.read("sonium.toml"),
            server.read("sonium-state.json"),
            server.read("users.json"),
        );
        server
            .store
            .request_restore(&backup.id, &Part::ALL)
            .unwrap();
        assert_eq!(server.start(), Start::Trial);

        if crashed {
            // Never got to confirm or to roll back: the next start does it.
            assert_eq!(server.start(), Start::RolledBack);
        } else {
            server.store.roll_back("cannot bind to port 1710");
        }

        let after = (
            server.read("sonium.toml"),
            server.read("sonium-state.json"),
            server.read("users.json"),
        );
        assert_eq!(after, before);
        let last = server.store.restore_status().last.unwrap();
        assert_eq!(last.outcome, Outcome::RolledBack);
        if !crashed {
            assert_eq!(last.error.as_deref(), Some("cannot bind to port 1710"));
        }
        assert_eq!(server.start(), Start::Normal);
    }
}

#[test]
fn files_that_did_not_exist_before_are_removed_by_the_way_back() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    std::fs::remove_file(server.path("sonium.toml")).unwrap();
    server
        .store
        .request_restore(&backup.id, &[Part::Config])
        .unwrap();
    assert_eq!(server.start(), Start::Trial);
    assert!(server.path("sonium.toml").exists());

    server.store.roll_back("no");

    assert!(!server.path("sonium.toml").exists());
}

#[test]
fn only_the_chosen_parts_change() {
    let server = Server::new();
    let dsp = json!({"enabled": true, "settings": {"limiter": {"drive_db": 3.0}}});
    let mut old = speaker("a", 40, "kitchen");
    old["dsp"] = dsp.clone();
    server.write_state(state(&[("kitchen", "Kitchen")], vec![old]));
    let backup = server.store.create(Reason::Manual).unwrap();

    // Since then: another volume and zone name, no processing, and a new speaker.
    let now = state(
        &[("kitchen", "Cocina")],
        vec![speaker("a", 90, "kitchen"), speaker("b", 50, "kitchen")],
    );

    server.write_state(now.clone());
    server
        .store
        .request_restore(&backup.id, &[Part::Sound])
        .unwrap();
    assert_eq!(server.start(), Start::Trial);
    server.store.confirm_start();
    let state = server.state();
    assert_eq!(state["groups"][0]["name"], "Cocina");
    assert_eq!(state["clients"][0]["volume"], 90);
    assert_eq!(state["clients"][0]["dsp"]["enabled"], true);

    server.write_state(now);
    server
        .store
        .request_restore(&backup.id, &[Part::Zones])
        .unwrap();
    assert_eq!(server.start(), Start::Trial);
    let state = server.state();
    assert_eq!(state["groups"][0]["name"], "Kitchen");
    assert_eq!(state["clients"][0]["volume"], 40);
    assert!(state["clients"][0].get("dsp").is_none());
    // The backup does not know this speaker. It stays.
    assert_eq!(state["clients"][1]["id"], "b");
    assert_eq!(server.read("sonium.toml"), CONFIG);
}

#[test]
fn a_newer_speaker_whose_zone_disappears_moves_to_the_default_zone() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    server.write_state(state(
        &[("default", "Default"), ("attic", "Attic")],
        vec![speaker("b", 50, "attic")],
    ));

    server
        .store
        .request_restore(&backup.id, &[Part::Zones])
        .unwrap();
    server.start();

    let state = server.state();
    let b = &state["clients"].as_array().unwrap()[1];
    assert_eq!((&b["id"], &b["group_id"]), (&json!("b"), &json!("default")));
}

#[test]
fn the_state_before_a_restore_is_kept_as_a_backup() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    server.write_state(state(&[("default", "Before")], vec![]));
    server
        .store
        .request_restore(&backup.id, &[Part::Zones])
        .unwrap();
    server.start();

    let kept = server
        .store
        .list()
        .into_iter()
        .find(|b| b.reason == Reason::BeforeRestore)
        .expect("no backup of the replaced state");
    server
        .store
        .request_restore(&kept.id, &[Part::Zones])
        .unwrap();
    server.store.confirm_start();
    server.start();
    assert_eq!(server.state()["groups"][0]["name"], "Before");
}

#[test]
fn sessions_do_not_survive_restored_users_and_the_secret_is_never_in_a_backup() {
    let server = Server::new();
    let secret = |text: &str| {
        serde_json::from_str::<Value>(text).unwrap()["jwt_secret"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old = secret(&server.read("users.json"));
    let backup = server.store.create(Reason::Manual).unwrap();
    for entry in std::fs::read_dir(server.path("backups")).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains(&old), "the backup contains the token secret");
    }

    server
        .store
        .request_restore(&backup.id, &[Part::Users])
        .unwrap();
    server.start();
    users(server.dir.path());

    assert_ne!(secret(&server.read("users.json")), old);
}

#[cfg(unix)]
#[test]
fn nobody_else_on_the_machine_can_read_backups() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    server
        .store
        .request_restore(&backup.id, &Part::ALL)
        .unwrap();
    assert_eq!(mode(&server.path("backups")), 0o700);
    for entry in std::fs::read_dir(server.path("backups")).unwrap() {
        assert_eq!(mode(&entry.unwrap().path()), 0o600);
    }
    let secrets = |server: &Server| {
        for name in server.names().iter().filter(|n| n.contains("restore")) {
            assert_eq!(mode(&server.path(name)), 0o600, "{name}");
        }
    };
    secrets(&server);
    server.start();
    secrets(&server);
}

#[test]
fn a_download_has_users_only_on_request_and_can_be_imported() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    let hash = "argon2id";
    let without = server.store.export(&backup.id, false).unwrap();
    assert!(!String::from_utf8_lossy(&without).contains(hash));
    let with = server.store.export(&backup.id, true).unwrap();
    assert!(String::from_utf8_lossy(&with).contains(hash));

    let other = Server::new();
    let imported = other.store.import(&without).unwrap();
    assert_eq!(imported.reason, Reason::Imported);
    assert_eq!(imported.created_at, backup.created_at);
    assert_eq!(imported.parts, [Part::Config, Part::Zones, Part::Sound]);
    let refused = other.store.request_restore(&imported.id, &[Part::Users]);
    assert!(matches!(refused, Err(BackupError::Invalid(_))));
    let imported = other.store.import(&with).unwrap();
    assert_eq!(imported.parts, Part::ALL);
}

#[test]
fn an_import_that_could_not_be_restored_is_refused() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    let good: Value =
        serde_json::from_slice(&server.store.export(&backup.id, true).unwrap()).unwrap();
    let with = |key: &str, value: Value| {
        let mut changed = good.clone();
        changed[key] = value;
        changed.to_string()
    };
    for (what, text) in [
        ("not JSON", "hello".to_owned()),
        ("another file", "{}".to_owned()),
        ("a later format", with("version", json!(99))),
        (
            "an invalid configuration",
            with("config", json!("[server]\nstream_port = 0\n")),
        ),
        ("an unreadable state", with("state", json!({"groups": 3}))),
        (
            "users without an admin",
            with("users", json!({"users": []})),
        ),
    ] {
        let result = server.store.import(text.as_bytes());
        assert!(
            matches!(result, Err(BackupError::Invalid(_))),
            "{what}: {result:?}"
        );
    }
    assert_eq!(server.store.list().len(), 1);
}

#[test]
fn ids_cannot_leave_the_directory() {
    let server = Server::new();
    server.store.create(Reason::Manual).unwrap();
    for id in ["../users", "..", "", "a/b", "a\\b", "x"] {
        let refused = |r: Result<(), BackupError>| matches!(r, Err(BackupError::NotFound));
        assert!(refused(server.store.delete(id)), "{id}");
        assert!(refused(server.store.export(id, true).map(|_| ())), "{id}");
        assert!(
            refused(server.store.request_restore(id, &Part::ALL)),
            "{id}"
        );
    }
    assert!(server.path("users.json").exists());
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

#[test]
fn one_backup_a_day_and_the_oldest_ones_go() {
    let server = Server::new();
    let first = at("2026-03-01T10:00:00Z");
    assert!(server.store.create_daily(first).unwrap().is_some());
    assert!(server
        .store
        .create_daily(first + Duration::hours(23))
        .unwrap()
        .is_none());
    let manual = server.store.create(Reason::Manual).unwrap();
    for day in 1..20 {
        assert!(server
            .store
            .create_daily(first + Duration::days(day))
            .unwrap()
            .is_some());
    }

    let list = server.store.list();
    let daily: Vec<_> = list.iter().filter(|b| b.reason == Reason::Daily).collect();
    assert_eq!(daily.len(), 14);
    assert_eq!(
        daily[0].created_at,
        first + Duration::days(19),
        "newest first"
    );
    assert!(
        list.iter().any(|b| b.id == manual.id),
        "a manual backup was removed"
    );
}

/// A Raspberry Pi has no clock of its own and may start years off.
#[test]
fn a_wrong_clock_does_not_stop_the_daily_backups() {
    let server = Server::new();
    let now = at("2026-03-01T10:00:00Z");
    server
        .store
        .create_daily(now + Duration::days(900))
        .unwrap();
    assert!(server.store.create_daily(now).unwrap().is_some());
    assert!(server
        .store
        .create_daily(now + Duration::minutes(10))
        .unwrap()
        .is_none());
}

#[test]
fn a_changed_configuration_leaves_a_backup_of_the_old_one() {
    let server = Server::new();
    server.store.write_config(CONFIG).unwrap();
    assert!(server.store.list().is_empty(), "nothing changed");

    for port in 2000..2012 {
        let text = format!("[server]\ncontrol_port = {port}\n");
        server.store.write_config(&text).unwrap();
        assert_eq!(server.read("sonium.toml"), text);
    }

    let list = server.store.list();
    assert_eq!(list.len(), 10);
    assert!(list.iter().all(|b| b.reason == Reason::BeforeChange));
    let newest = server.store.export(&list[0].id, false).unwrap();
    assert!(String::from_utf8(newest).unwrap().contains("2010"));
}

/// The old file stays complete until the new one is: whoever has it open sees the old contents.
#[cfg(unix)]
#[test]
fn the_configuration_is_replaced_not_rewritten() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let server = Server::new();
    let real = server.path("real.toml");
    std::fs::rename(server.path("sonium.toml"), &real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&real, server.path("sonium.toml")).unwrap();
    let mut open = std::fs::File::open(&real).unwrap();

    server.store.write_config("[server]\n").unwrap();

    let mut seen = String::new();
    open.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, CONFIG);
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "[server]\n");
    let link = std::fs::symlink_metadata(server.path("sonium.toml")).unwrap();
    assert!(link.is_symlink(), "the link was replaced by a file");
    let mode = std::fs::metadata(&real).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
}

#[test]
fn the_preview_names_what_would_change() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    let unchanged = server.store.preview(&backup.id).unwrap();
    assert!(unchanged.iter().all(|p| p.changes.is_empty() && !p.changed));

    server.write(
        "sonium.toml",
        "[server]\ncontrol_port = 9999\n\n[[streams]]\nid = \"vinyl\"\nsource = \"/tmp/v\"\n",
    );
    server.write_state(state(
        &[("default", "Default"), ("attic", "Attic")],
        vec![speaker("a", 90, "default"), speaker("b", 50, "attic")],
    ));
    let preview = server.store.preview(&backup.id).unwrap();
    let preview = serde_json::to_value(preview).unwrap();

    let changes = |part: &str| {
        preview
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["part"] == part)
            .unwrap()["changes"]
            .as_array()
            .unwrap()
            .clone()
    };
    let config = changes("config");
    assert!(config.contains(&json!({
        "kind": "changed", "what": "setting", "name": "server.control_port",
        "from": "9999", "to": "1711",
    })));
    assert!(config.contains(&json!({"kind": "removed", "what": "source", "name": "vinyl"})));
    assert!(config.contains(&json!({"kind": "added", "what": "source", "name": "radio"})));
    let zones = changes("zones");
    assert!(zones.contains(&json!({"kind": "added", "what": "zone", "name": "Kitchen"})));
    assert!(zones.contains(&json!({"kind": "removed", "what": "zone", "name": "Attic"})));
    assert!(zones.contains(&json!({
        "kind": "changed", "what": "speaker", "name": "a", "fields": ["volume", "zone"],
    })));
    assert!(zones.contains(&json!({
        "kind": "changed", "what": "speaker", "name": "b", "fields": ["zone"],
    })));
    assert!(changes("users").is_empty());
}

#[test]
fn a_requested_restore_can_be_cancelled() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    server
        .store
        .request_restore(&backup.id, &[Part::Config])
        .unwrap();
    let pending = server.store.restore_status().pending.unwrap();
    assert_eq!((pending.id, pending.parts), (backup.id, vec![Part::Config]));

    server.store.cancel_restore().unwrap();

    assert!(server.store.restore_status().pending.is_none());
    assert_eq!(server.start(), Start::Normal);
}

/// The backup was deleted, or removed to make room, before the server restarted.
#[test]
fn a_requested_restore_does_not_need_the_backup_any_more() {
    let server = Server::new();
    let backup = server.store.create(Reason::Manual).unwrap();
    server.write("sonium.toml", "[server]\n");
    server
        .store
        .request_restore(&backup.id, &[Part::Config])
        .unwrap();
    server.store.delete(&backup.id).unwrap();

    assert_eq!(server.start(), Start::Trial);
    assert_eq!(server.read("sonium.toml"), CONFIG);
}
