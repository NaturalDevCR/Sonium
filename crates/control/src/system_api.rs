//! System information, dependency status, and lightweight log access.

use std::path::Path;
use std::sync::Arc;

use axum::{
    extract::{Path as AxumPath, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use chrono::{DateTime, Local};
use serde::Deserialize;
use serde::Serialize;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

use crate::auth::{Claims, UserStore};
use crate::auth_api::AuthUser;

pub fn router(store: Arc<UserStore>) -> Router {
    Router::new()
        .route("/system/info", get(get_system_info))
        .route("/system/logs", get(get_logs))
        .route("/system/restart", post(post_restart))
        .route(
            "/system/dependencies/:id/:action",
            post(post_dependency_action),
        )
        .layer(middleware::from_fn_with_state(
            store.clone(),
            require_admin_auth,
        ))
        .with_state(store)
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

#[derive(Serialize)]
struct SystemInfo {
    os: String,
    arch: String,
    audio_stack: Vec<String>,
    package_manager: Option<String>,
    dependencies: Vec<DependencyInfo>,
}

#[derive(Serialize)]
struct DependencyInfo {
    id: String,
    label: String,
    binary: String,
    installed: bool,
    version: Option<String>,
    purpose: String,
    install_hint: Option<String>,
    update_hint: Option<String>,
    remove_hint: Option<String>,
}

#[derive(Serialize)]
struct DependencyActionResult {
    command: String,
    success: bool,
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

#[derive(Serialize)]
struct RestartResponse {
    message: String,
}

struct RestartCommand {
    program: String,
    args: Vec<String>,
    label: String,
}

async fn get_system_info() -> Json<SystemInfo> {
    let package_manager = detect_package_manager().await;
    let audio_stack = detect_audio_stack().await;
    let deps = [
        (
            "ffmpeg",
            "FFmpeg",
            "ffmpeg",
            "Decode files, radio streams, devices, TCP wrappers",
        ),
        (
            "shairport-sync",
            "Shairport Sync",
            "shairport-sync",
            "AirPlay receiver source",
        ),
        ("mpd", "MPD", "mpd", "Music Player Daemon FIFO source"),
        (
            "librespot",
            "librespot",
            "librespot",
            "Spotify Connect source",
        ),
    ];

    let mut dependencies = Vec::new();
    for (id, label, binary, purpose) in deps {
        let installed = command_exists(binary).await;
        let version = if installed {
            version_of(binary).await
        } else {
            None
        };
        dependencies.push(DependencyInfo {
            id: id.to_owned(),
            label: label.to_owned(),
            binary: binary.to_owned(),
            installed,
            version,
            purpose: purpose.to_owned(),
            install_hint: package_hint(package_manager.as_deref(), "install", id),
            update_hint: package_hint(package_manager.as_deref(), "update", id),
            remove_hint: package_hint(package_manager.as_deref(), "remove", id),
        });
    }

    Json(SystemInfo {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        audio_stack,
        package_manager,
        dependencies,
    })
}

#[derive(Debug, Deserialize)]
struct LogsQuery {
    since: Option<String>,
    lines: Option<usize>,
}

#[derive(Clone, Copy)]
struct LogWindow {
    since: Option<DateTime<Local>>,
    limit: usize,
}

async fn get_logs(Query(query): Query<LogsQuery>) -> Response {
    let window = match log_window(query) {
        Ok(window) => window,
        Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };

    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("SONIUM_LOG_FILE") {
        candidates.push(path);
    }
    candidates.extend(
        [
            "/var/log/sonium/server.log",
            "/var/log/sonium/sonium-server.log",
            "sonium.log",
            "./sonium.log",
            "./run/sonium.log",
            "run/sonium.log",
        ]
        .into_iter()
        .map(str::to_owned),
    );

    for path in candidates {
        if Path::new(&path).exists() {
            match read_log_file(&path, window).await {
                Ok(logs) => {
                    return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], logs)
                        .into_response();
                }
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                }
            }
        }
    }

    if command_exists("journalctl").await {
        for unit in ["sonium-server", "sonium-server.service", "sonium"] {
            let mut args = vec![
                "-u".to_owned(),
                unit.to_owned(),
                "-n".to_owned(),
                window.limit.to_string(),
                "--no-pager".to_owned(),
                "-o".to_owned(),
                "short-iso".to_owned(),
            ];
            if let Some(since) = window.since {
                args.push("--since".to_owned());
                args.push(since.format("%Y-%m-%d %H:%M:%S").to_string());
            }
            match Command::new("journalctl").args(args).output().await {
                Ok(output) if output.status.success() && !output.stdout.is_empty() => {
                    return (
                        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                        String::from_utf8_lossy(&output.stdout).to_string(),
                    )
                        .into_response();
                }
                _ => {}
            }
        }
        let mut args = vec![
            "-t".to_owned(),
            "sonium-server".to_owned(),
            "-n".to_owned(),
            window.limit.to_string(),
            "--no-pager".to_owned(),
            "-o".to_owned(),
            "short-iso".to_owned(),
        ];
        if let Some(since) = window.since {
            args.push("--since".to_owned());
            args.push(since.format("%Y-%m-%d %H:%M:%S").to_string());
        }
        match Command::new("journalctl").args(args).output().await {
            Ok(output) if output.status.success() && !output.stdout.is_empty() => {
                return (
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    String::from_utf8_lossy(&output.stdout).to_string(),
                )
                    .into_response();
            }
            _ => {}
        }
    }

    (
        StatusCode::OK,
        "No readable Sonium log file found. If running under systemd, grant journal access or configure file logging.",
    )
        .into_response()
}

async fn post_restart() -> Response {
    match restart_command().await {
        Ok(Some(cmd)) => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(350)).await;
                tracing::warn!(command = %cmd.label, "Sonium server restart requested via control API");

                // Use spawn() instead of output() — systemctl will send SIGTERM to this
                // process, so we won't be alive to read the command's exit status anyway.
                // The child outlives us and systemd handles the restart.
                match Command::new(&cmd.program).args(&cmd.args).spawn() {
                    Ok(_child) => {}
                    Err(e) => tracing::error!("Failed to spawn restart command: {e}"),
                }
            });

            Json(RestartResponse {
                message: "Sonium server restart requested".to_owned(),
            })
            .into_response()
        }
        Ok(None) => {
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(350)).await;
                tracing::warn!("Sonium server restart requested via control API");
                // If a dev supervisor restarts on failure, this brings Sonium
                // back. Foreground runs simply exit.
                std::process::exit(75);
            });

            Json(RestartResponse {
                message: "Sonium server restart requested".to_owned(),
            })
            .into_response()
        }
        Err(message) => (StatusCode::FORBIDDEN, Json(RestartResponse { message })).into_response(),
    }
}

async fn post_dependency_action(AxumPath((id, action)): AxumPath<(String, String)>) -> Response {
    let Some(package_manager) = detect_package_manager().await else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "No supported package manager detected",
        )
            .into_response();
    };

    let Some(spec) = package_command(&package_manager, &action, &id) else {
        return (
            StatusCode::BAD_REQUEST,
            "Unsupported dependency/action/package-manager combination",
        )
            .into_response();
    };

    let command_label = std::iter::once(spec.program.as_str())
        .chain(spec.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");

    match timeout(
        Duration::from_secs(180),
        Command::new(&spec.program).args(&spec.args).output(),
    )
    .await
    {
        Ok(Ok(output)) => Json(DependencyActionResult {
            command: command_label,
            success: output.status.success(),
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
        .into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{command_label}: {e}"),
        )
            .into_response(),
        Err(_) => (
            StatusCode::REQUEST_TIMEOUT,
            format!("{command_label}: command timed out"),
        )
            .into_response(),
    }
}

async fn command_exists(binary: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {binary} >/dev/null 2>&1")])
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn command_path(binary: &str) -> Option<String> {
    let output = Command::new("sh")
        .args(["-c", &format!("command -v {binary}")])
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
}

async fn running_as_root() -> bool {
    let Ok(output) = Command::new("id").arg("-u").output().await else {
        return false;
    };

    output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "0"
}

async fn sudo_allows_restart(sudo: &str, systemctl: &str) -> bool {
    Command::new(sudo)
        .args(["-n", "-l", systemctl, "restart", "sonium-server.service"])
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn restart_command() -> Result<Option<RestartCommand>, String> {
    if !Path::new("/run/systemd/system").exists() {
        return Ok(None);
    }

    let Some(systemctl) = command_path("systemctl").await else {
        return Ok(None);
    };

    if running_as_root().await {
        return Ok(Some(RestartCommand {
            label: format!("{systemctl} restart sonium-server.service"),
            program: systemctl,
            args: vec!["restart".to_owned(), "sonium-server.service".to_owned()],
        }));
    }

    if let Some(sudo) = command_path("sudo").await {
        if sudo_allows_restart(&sudo, &systemctl).await {
            return Ok(Some(RestartCommand {
                label: format!("{sudo} -n {systemctl} restart sonium-server.service"),
                program: sudo,
                args: vec![
                    "-n".to_owned(),
                    systemctl,
                    "restart".to_owned(),
                    "sonium-server.service".to_owned(),
                ],
            }));
        }
    }

    Err(
        "Restart is not permitted for the sonium-server process. Re-run the installer to install the Sonium restart permission, or restart manually with: sudo systemctl restart sonium-server.service"
            .to_owned(),
    )
}

async fn version_of(binary: &str) -> Option<String> {
    let output = Command::new(binary).arg("--version").output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| line.trim().to_owned())
}

async fn detect_package_manager() -> Option<String> {
    for candidate in ["brew", "apt", "dnf", "pacman", "zypper"] {
        if command_exists(candidate).await {
            return Some(candidate.to_owned());
        }
    }
    None
}

async fn detect_audio_stack() -> Vec<String> {
    let mut stacks = Vec::new();
    if command_exists("pactl").await {
        stacks.push("PulseAudio / PipeWire Pulse".to_owned());
    }
    if command_exists("pw-cli").await || command_exists("wpctl").await {
        stacks.push("PipeWire".to_owned());
    }
    if command_exists("arecord").await || command_exists("aplay").await {
        stacks.push("ALSA".to_owned());
    }
    if std::env::consts::OS == "macos" {
        stacks.push("CoreAudio".to_owned());
    }
    stacks
}

fn package_hint(manager: Option<&str>, action: &str, package: &str) -> Option<String> {
    let pkg = match (manager, package) {
        (Some("brew"), "mpd") => "mpd",
        (Some("apt"), "shairport-sync") => "shairport-sync",
        (Some("apt"), "librespot") => "librespot",
        (_, pkg) => pkg,
    };

    let command = match (manager?, action) {
        ("brew", "install") => format!("brew install {pkg}"),
        ("brew", "update") => format!("brew upgrade {pkg}"),
        ("brew", "remove") => format!("brew uninstall {pkg}"),
        ("apt", "install") => format!("sudo apt install {pkg}"),
        ("apt", "update") => format!("sudo apt install --only-upgrade {pkg}"),
        ("apt", "remove") => format!("sudo apt remove {pkg}"),
        ("dnf", "install") => format!("sudo dnf install {pkg}"),
        ("dnf", "update") => format!("sudo dnf update {pkg}"),
        ("dnf", "remove") => format!("sudo dnf remove {pkg}"),
        ("pacman", "install") => format!("sudo pacman -S {pkg}"),
        ("pacman", "update") => format!("sudo pacman -Syu {pkg}"),
        ("pacman", "remove") => format!("sudo pacman -R {pkg}"),
        ("zypper", "install") => format!("sudo zypper install {pkg}"),
        ("zypper", "update") => format!("sudo zypper update {pkg}"),
        ("zypper", "remove") => format!("sudo zypper remove {pkg}"),
        _ => return None,
    };

    Some(command)
}

struct CommandSpec {
    program: String,
    args: Vec<String>,
}

fn package_command(manager: &str, action: &str, package: &str) -> Option<CommandSpec> {
    let pkg = package_name(manager, package)?;
    let (program, args): (&str, Vec<&str>) = match (manager, action) {
        ("brew", "install") => ("brew", vec!["install", pkg]),
        ("brew", "update") => ("brew", vec!["upgrade", pkg]),
        ("brew", "remove") => ("brew", vec!["uninstall", pkg]),
        ("apt", "install") => ("sudo", vec!["-n", "apt-get", "install", "-y", pkg]),
        ("apt", "update") => (
            "sudo",
            vec!["-n", "apt-get", "install", "--only-upgrade", "-y", pkg],
        ),
        ("apt", "remove") => ("sudo", vec!["-n", "apt-get", "remove", "-y", pkg]),
        ("dnf", "install") => ("sudo", vec!["-n", "dnf", "install", "-y", pkg]),
        ("dnf", "update") => ("sudo", vec!["-n", "dnf", "upgrade", "-y", pkg]),
        ("dnf", "remove") => ("sudo", vec!["-n", "dnf", "remove", "-y", pkg]),
        ("pacman", "install") => ("sudo", vec!["-n", "pacman", "-S", "--noconfirm", pkg]),
        ("pacman", "update") => ("sudo", vec!["-n", "pacman", "-Syu", "--noconfirm", pkg]),
        ("pacman", "remove") => ("sudo", vec!["-n", "pacman", "-R", "--noconfirm", pkg]),
        ("zypper", "install") => (
            "sudo",
            vec!["-n", "zypper", "--non-interactive", "install", pkg],
        ),
        ("zypper", "update") => (
            "sudo",
            vec!["-n", "zypper", "--non-interactive", "update", pkg],
        ),
        ("zypper", "remove") => (
            "sudo",
            vec!["-n", "zypper", "--non-interactive", "remove", pkg],
        ),
        _ => return None,
    };

    Some(CommandSpec {
        program: program.to_owned(),
        args: args.into_iter().map(str::to_owned).collect(),
    })
}

fn package_name(manager: &str, package: &str) -> Option<&'static str> {
    match (manager, package) {
        (_, "ffmpeg") => Some("ffmpeg"),
        (_, "shairport-sync") => Some("shairport-sync"),
        (_, "mpd") => Some("mpd"),
        (_, "librespot") => Some("librespot"),
        _ => None,
    }
}

fn log_window(query: LogsQuery) -> Result<LogWindow, String> {
    let limit = query.lines.unwrap_or(400).clamp(50, 2_000);
    let since = match query
        .since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
    {
        Some(raw) => Some(parse_since(raw)?),
        None => None,
    };
    Ok(LogWindow { since, limit })
}

fn parse_since(raw: &str) -> Result<DateTime<Local>, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.with_timezone(&Local));
    }

    let invalid =
        || "since must be all, an RFC3339 timestamp, or a duration like 2h, 30m, 1d".to_owned();
    let unit = raw.chars().next_back().ok_or_else(invalid)?;
    let amount = raw.strip_suffix(unit).ok_or_else(invalid)?;
    let amount: i64 = amount.parse().map_err(|_| invalid())?;

    let duration = match unit {
        'm' => chrono::Duration::try_minutes(amount),
        'h' => chrono::Duration::try_hours(amount),
        'd' => chrono::Duration::try_days(amount),
        _ => return Err("since duration must end in m, h, or d".to_owned()),
    };

    duration
        .and_then(|duration| Local::now().checked_sub_signed(duration))
        .ok_or_else(|| "since duration is too long".to_owned())
}

async fn read_log_file(path: &str, window: LogWindow) -> std::io::Result<String> {
    let select = |content: &[u8]| -> Vec<String> {
        let content = String::from_utf8_lossy(content);
        match window.since {
            Some(since) => filter_lines_since(&content, since),
            None => content.lines().map(str::to_owned).collect(),
        }
    };
    let mut lines = select(&tokio::fs::read(path).await?);
    if lines.len() < window.limit {
        // The log started over recently: continue in the previous file.
        if let Ok(previous) = tokio::fs::read(format!("{path}.1")).await {
            let mut all = select(&previous);
            all.append(&mut lines);
            lines = all;
        }
    }
    let skip = lines.len().saturating_sub(window.limit);
    Ok(lines.split_off(skip).join("\n"))
}

fn filter_lines_since(content: &str, since: DateTime<Local>) -> Vec<String> {
    let mut keep_multiline_continuation = false;
    content
        .lines()
        .filter_map(|line| match parse_log_line_time(line) {
            Some(ts) => {
                keep_multiline_continuation = ts >= since;
                keep_multiline_continuation.then(|| line.to_owned())
            }
            None if keep_multiline_continuation => Some(line.to_owned()),
            None => None,
        })
        .collect()
}

fn parse_log_line_time(line: &str) -> Option<DateTime<Local>> {
    let first = line.split_whitespace().next()?;
    DateTime::parse_from_rfc3339(first)
        .ok()
        .map(|dt| dt.with_timezone(&Local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_rejects_odd_input_without_panicking() {
        assert!(parse_since("2h").is_ok());
        assert!(parse_since("2026-01-01T00:00:00Z").is_ok());
        for raw in ["", "h", "5é", "5x", "9223372036854775807d", "100000000000d"] {
            assert!(parse_since(raw).is_err(), "{raw}");
        }
    }

    #[tokio::test]
    async fn logs_continue_in_the_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sonium.log");
        std::fs::write(dir.path().join("sonium.log.1"), b"a\nb\xff\n").unwrap();
        std::fs::write(&path, "c\n").unwrap();
        let window = |limit| LogWindow { since: None, limit };
        let path = path.to_str().unwrap();
        assert_eq!(
            read_log_file(path, window(2)).await.unwrap(),
            "b\u{fffd}\nc"
        );
        assert_eq!(read_log_file(path, window(1)).await.unwrap(), "c");
    }
}
