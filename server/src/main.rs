mod auto_buffer;
mod broadcaster;
mod control_server;
mod duck;
mod encoder;
mod logfile;
mod media;
mod metrics;
mod nack_router;
mod playback;
mod session;
mod streamreader;

use anyhow::Context;
use clap::Parser;
use socket2::{SockRef, TcpKeepalive};
use std::{io::Read, net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::prelude::*;

use tokio::time::Duration;

use sonium_common::config::{ServerConfig, StreamSource};
use sonium_control::backup::{BackupStore, Start};
use sonium_control::{ws::Event, EventBus, PersistenceStore, ServerState, UserStore};
use sonium_transport::TransportMode;

use broadcaster::{new_registry, register, BroadcasterRegistry};

#[derive(Parser)]
#[command(
    name = "sonium-server",
    version,
    about = "Sonium multiroom audio server"
)]
struct Cli {
    /// Config file path.
    #[arg(
        short,
        long,
        value_name = "FILE",
        default_value = "sonium.toml",
        env = "SONIUM_CONFIG"
    )]
    config: PathBuf,

    /// Override: TCP port for audio stream.
    #[arg(long, value_name = "PORT", env = "SONIUM_STREAM_PORT")]
    stream_port: Option<u16>,

    /// Override: HTTP port for the control API and web UI.
    #[arg(long, value_name = "PORT", env = "SONIUM_CONTROL_PORT")]
    control_port: Option<u16>,

    /// Override: bind address.
    #[arg(long, value_name = "ADDR", env = "SONIUM_BIND")]
    bind: Option<String>,

    /// Override: log level (trace/debug/info/warn/error).
    #[arg(short, long, value_name = "LEVEL", env = "SONIUM_LOG")]
    log: Option<String>,

    /// Disable mDNS advertisement.
    #[arg(long, env = "SONIUM_NO_MDNS")]
    no_mdns: bool,

    /// Read the initial admin password from standard input and exit (only if no users exist).
    ///
    /// This intentionally accepts no value: passing a password on the command
    /// line would expose it to process inspection and shell history.
    #[arg(long)]
    init_admin: bool,

    /// Parse and semantically validate the explicit configuration, then exit.
    #[arg(long, conflicts_with = "init_admin")]
    check_config: bool,
}

fn read_initial_admin_password(mut reader: impl Read) -> anyhow::Result<String> {
    let mut password = String::new();
    reader
        .read_to_string(&mut password)
        .context("could not read the initial admin password from standard input")?;
    let password = password.trim_end_matches(['\r', '\n']).to_owned();
    if password.is_empty() {
        anyhow::bail!("initial admin password from standard input must not be empty");
    }
    Ok(password)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let backups = Arc::new(BackupStore::new(&cli.config));
    // Before anything reads the files that a backup may replace.
    let start = if cli.check_config || cli.init_admin {
        Start::Normal
    } else {
        backups.begin_start()
    };
    let result = run(cli, backups.clone(), start).await;
    if let (Start::Trial, Err(error)) = (start, &result) {
        // Does nothing once the start was confirmed.
        backups.roll_back(&format!("{error:#}"));
    }
    result
}

async fn run(cli: Cli, backups: Arc<BackupStore>, start: Start) -> anyhow::Result<()> {
    let loaded_config = std::fs::read_to_string(&cli.config).ok();
    let mut cfg = if cli.check_config {
        ServerConfig::from_file(&cli.config)
    } else {
        ServerConfig::from_file_or_default(&cli.config)
    }
    .with_context(|| format!("cannot load configuration {}", cli.config.display()))?;

    if let Some(p) = cli.stream_port {
        cfg.server.stream_port = p;
    }
    if let Some(p) = cli.control_port {
        cfg.server.control_port = p;
    }
    if let Some(b) = cli.bind {
        cfg.server.bind = b;
    }
    if let Some(l) = cli.log {
        cfg.log.level = l;
    }
    if cli.no_mdns {
        cfg.server.mdns = false;
    }
    cfg.validate()
        .with_context(|| format!("invalid configuration {}", cli.config.display()))?;
    if cli.check_config {
        println!("configuration is valid: {}", cli.config.display());
        return Ok(());
    }
    let audio_bind = cfg
        .server
        .bind
        .parse()
        .expect("validated server.bind must be an IP address");
    let control_bind = cfg
        .server
        .control_bind
        .parse()
        .expect("validated server.control_bind must be an IP address");

    // `Path::new("sonium.toml").parent()` is `Some("")`; treat it as the
    // current directory so relative config paths (the default) work.
    let config_dir = cli
        .config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let log_path = config_dir.join("sonium.log");
    let log_dir = log_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!("cannot create {}: {e}", log_dir.display());
    }
    std::env::set_var("SONIUM_LOG_FILE", &log_path);
    let log_file: Box<dyn std::io::Write + Send> = match logfile::RotatingFile::open(&log_path) {
        Ok(file) => Box::new(file),
        Err(e) => {
            eprintln!(
                "cannot write {}: {e}; logging to standard output only",
                log_path.display()
            );
            Box::new(std::io::sink())
        }
    };
    let (file_writer, _log_guard) = tracing_appender::non_blocking(log_file);

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        format!("{},mdns_sd::service_daemon=off", cfg.log.level)
            .parse()
            .unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("info,mdns_sd::service_daemon=off")
            })
    });
    let stdout_layer = tracing_subscriber::fmt::layer()
        .with_timer(tracing_subscriber::fmt::time::ChronoLocal::rfc_3339())
        .with_target(false)
        .with_thread_ids(false)
        .with_ansi(false)
        .compact();
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(file_writer)
        .with_timer(tracing_subscriber::fmt::time::ChronoLocal::rfc_3339())
        .with_ansi(false)
        .with_target(false)
        .with_thread_ids(false)
        .compact();
    tracing_subscriber::registry()
        .with(env_filter)
        .with(stdout_layer)
        .with(file_layer)
        .init();

    let local_ip = local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "unknown".into());

    info!(
        version = env!("CARGO_PKG_VERSION"),
        local_ip = local_ip,
        stream_port = cfg.server.stream_port,
        control_port = cfg.server.control_port,
        streams = cfg.streams.len(),
        "Sonium server starting"
    );
    if start == Start::RolledBack {
        let reason = backups.restore_status().last.and_then(|last| last.error);
        warn!(
            reason,
            "The requested backup was not restored; the previous files are back"
        );
    }

    // ── Shutdown coordination ─────────────────────────────────────────────
    let shutdown = CancellationToken::new();

    // One-time initialization if requested.
    if cli.init_admin {
        let password = read_initial_admin_password(std::io::stdin().lock())?;
        UserStore::load_or_init(&config_dir, Some(password))?;
        info!("Admin account initialized (if it didn't exist).");
        return Ok(());
    }

    // Auth: load users from config directory.
    let auth = UserStore::load_or_init(&config_dir, None)?;

    // State persistence: load from sonium-state.json.
    let persistence = Arc::new(PersistenceStore::new(&config_dir));
    let saved = persistence.load();

    let events = Arc::new(EventBus::new());
    let state = Arc::new(ServerState::new_with_known_client_limit(
        events,
        Some(persistence),
        saved.clients,
        saved.streams,
        cfg.server.max_known_clients,
    ));
    state.set_client_removal_hook(Arc::new(metrics::forget_client));
    state.set_stream_status_hook(Arc::new(metrics::update_stream_status));
    let registry = new_registry();

    // Auto-assign a UDP port when the transport mode requires it but udp_port was left at 0.
    let effective_udp_port = if cfg.server.transport.udp_port > 0 {
        cfg.server.transport.udp_port
    } else if matches!(
        cfg.server.transport.mode,
        TransportMode::RtpUdp | TransportMode::Rist
    ) {
        cfg.server.stream_port + 2
    } else {
        0
    };

    // Initialise runtime config from the loaded config file.
    state.set_transport_config(cfg.server.transport.mode, effective_udp_port);
    state.set_timezone(cfg.timezone.clone());

    // Restore persisted groups before any clients connect.
    state.restore_groups(saved.groups);
    state.restore_dsp_presets(saved.dsp_presets);

    // ── One stream reader per configured source ───────────────────────────
    for stream_cfg in &cfg.streams {
        let buffer_ms_overridden = stream_cfg.buffer_ms.is_some();
        let chunk_ms_overridden = stream_cfg.chunk_ms.is_some();
        let effective_buffer_ms = cfg.effective_buffer_ms(stream_cfg);
        let effective_chunk_ms = cfg.effective_chunk_ms(stream_cfg);
        let mut runtime_stream = stream_cfg.clone();
        runtime_stream.buffer_ms = Some(effective_buffer_ms);
        runtime_stream.chunk_ms = Some(effective_chunk_ms);
        let (cancel, handle) = spawn_stream(
            runtime_stream,
            StreamRuntimeConfig {
                effective_buffer_ms,
                buffer_ms_overridden,
                effective_chunk_ms,
                chunk_ms_overridden,
            },
            registry.clone(),
            state.clone(),
            shutdown.clone(),
        );
        drop((cancel, handle));
    }

    let configured: Vec<String> = cfg.streams.iter().map(|s| s.id.clone()).collect();
    state.finish_stream_registration(&configured);

    // ── One-shot media worker (announcements / TTS / play_media) ─────────
    state.set_media_backend(media::spawn_worker(
        registry.clone(),
        state.clone(),
        cfg.clone(),
    ));

    state.set_playback_backend(playback::spawn_worker(
        registry.clone(),
        state.clone(),
        cfg.clone(),
    ));

    // ── Heartbeat task (pushes uptime to connected web UIs every 5 s) ─────
    {
        let state = state.clone();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let uptime = state.uptime_secs();
                        state.events().emit(Event::Heartbeat { uptime_s: uptime });
                        metrics::UPTIME_SECONDS.set(uptime);
                    }
                    _ = cancel.cancelled() => break,
                }
            }
        });
    }

    // Announcement deadlines must progress even when the REST API is idle and
    // every target client is offline.  The scheduler itself is deterministic;
    // this task only supplies wall-clock observations.
    {
        let state = state.clone();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(50));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        state.expire_announcements(
                            sonium_sync::time_provider::now_us() / 1_000,
                        );
                    }
                    _ = cancel.cancelled() => break,
                }
            }
        });
    }

    // ── HTTP control server (REST API + embedded web UI) ──────────────────
    let control_addr = SocketAddr::new(control_bind, cfg.server.control_port);
    match TcpListener::bind(&control_addr).await {
        Ok(listener) => {
            let state = state.clone();
            let auth = auth.clone();
            let backups = backups.clone();
            let cancel = shutdown.clone();
            tokio::spawn(async move {
                tokio::select! {
                    result = control_server::run(state, auth, backups, loaded_config, None, listener) => {
                        if let Err(e) = result {
                            warn!("Control server error: {e}");
                        }
                    }
                    _ = cancel.cancelled() => {
                        info!("Control server shutting down");
                    }
                }
            });
        }
        // Without it nobody could choose another backup.
        Err(e) if start == Start::Trial => {
            return Err(e).with_context(|| format!("cannot bind to {control_addr}"));
        }
        Err(e) => warn!("Control server error: cannot bind to {control_addr}: {e}"),
    }

    // ── Daily backups ─────────────────────────────────────────────────────
    {
        let backups = backups.clone();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            // Not while the server starts, and with time for the clock to be set.
            let mut next = Duration::from_secs(120);
            while cancel
                .run_until_cancelled(tokio::time::sleep(next))
                .await
                .is_some()
            {
                next = Duration::from_secs(600);
                let backups = backups.clone();
                let result =
                    tokio::task::spawn_blocking(move || backups.create_daily(chrono::Utc::now()));
                if let Ok(Err(error)) = result.await {
                    warn!(%error, "Could not make the daily backup");
                }
            }
        });
    }

    // ── mDNS advertisement ────────────────────────────────────────────────
    if cfg.server.mdns {
        let host = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "sonium".into());
        let sp = cfg.server.stream_port;
        let cp = cfg.server.control_port;
        let cfg_compat = cfg.server.snapcast_compat;
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = sonium_control::discovery::advertise(&host, sp, cp, cfg_compat) => {}
                _ = cancel.cancelled() => {
                    info!("mDNS advertisement stopped");
                }
            }
        });
    }

    // ── UDP socket for RTP/UDP media delivery (Phase 2) ──────────────────
    let udp_socket: Option<Arc<UdpSocket>> = if effective_udp_port > 0 {
        let udp_addr = SocketAddr::new(audio_bind, effective_udp_port);
        match UdpSocket::bind(&udp_addr).await {
            Ok(sock) => {
                info!("RTP/UDP media socket bound to {udp_addr}");
                Some(Arc::new(sock))
            }
            Err(e) => {
                warn!("Failed to bind UDP media socket on {udp_addr}: {e}");
                None
            }
        }
    } else {
        None
    };

    // ── NACK router for ARQ transport (Phase 3) ────────────────────────
    let nack_router = nack_router::NackRouter::new();
    if let Some(ref sock) = udp_socket {
        let router_clone = nack_router.clone();
        let sock_clone = sock.clone();
        let _nack_router_task = router_clone.spawn_recv_loop(sock_clone);
        info!("NACK router started for ARQ transport");
    }

    // ── TCP listener for audio clients ────────────────────────────────────
    let addr = SocketAddr::new(audio_bind, cfg.server.stream_port);
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("cannot bind to {addr}"))?;
    info!("Listening for audio clients on {addr}");
    if start == Start::Trial {
        backups.confirm_start();
    }
    let session_capacity = Arc::new(Semaphore::new(cfg.server.max_clients));

    // ── Accept loop with graceful shutdown ─────────────────────────────────
    let shutdown_signal = shutdown_signal();
    tokio::pin!(shutdown_signal);

    loop {
        tokio::select! {
            (stream, peer) = streamreader::accept_retrying("audio client", || listener.accept()) => {
                let permit = match session::ClientSessionPermit::try_acquire(session_capacity.clone()) {
                    Ok(permit) => permit,
                    Err(error) => {
                        warn!(%peer, %error, "Rejecting client: session capacity reached");
                        continue;
                    }
                };
                let _ = stream.set_nodelay(true);
                configure_tcp_stream(&stream);
                info!(%peer, "New client connected");
                let registry = registry.clone();
                let session_cfg = cfg.clone();
                let state    = state.clone();
                let cancel   = shutdown.clone();
                let udp_sock = udp_socket.clone();
                let nack_rtr = nack_router.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        result = session::handle(stream, peer, registry, session_cfg, state, udp_sock, nack_rtr, permit) => {
                            if let Err(e) = result {
                                warn!(%peer, "Session error: {e}");
                            }
                        }
                        _ = cancel.cancelled() => {
                            info!(%peer, "Session cancelled by shutdown");
                        }
                    }
                    info!(%peer, "Client disconnected");
                });
            }

            _ = &mut shutdown_signal => {
                info!("Shutdown signal received — stopping server");
                shutdown.cancel();
                // Give spawned tasks a moment to clean up
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                info!("Sonium server stopped cleanly");
                break;
            }
        }
    }

    Ok(())
}

fn configure_tcp_stream(stream: &TcpStream) {
    let sock = SockRef::from(stream);

    // Bump the kernel send buffer to absorb bursty audio frame writes.
    // 256 KB provides headroom for short-term TCP backpressure.
    if let Err(e) = sock.set_send_buffer_size(262_144) {
        warn!("Could not set TCP SO_SNDBUF: {e}");
    }

    if let Err(e) = sock.set_keepalive(true) {
        warn!("Could not enable TCP keepalive: {e}");
    }

    // Expedited Forwarding DSCP (46) shifted into the IPv4 TOS byte. Routers
    // may ignore it, but honoring networks can prioritize latency-sensitive audio.
    if let Err(e) = sock.set_tos_v4(46 << 2) {
        warn!("Could not set TCP DSCP/TOS priority: {e}");
    }

    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    if let Err(e) = sock.set_tcp_keepalive(&keepalive) {
        warn!("Could not configure TCP keepalive: {e}");
    }
}

struct StreamRuntimeConfig {
    effective_buffer_ms: u32,
    buffer_ms_overridden: bool,
    effective_chunk_ms: u32,
    chunk_ms_overridden: bool,
}

fn spawn_stream(
    stream_cfg: StreamSource,
    runtime: StreamRuntimeConfig,
    registry: Arc<BroadcasterRegistry>,
    state: Arc<ServerState>,
    shutdown: CancellationToken,
) -> (CancellationToken, JoinHandle<()>) {
    let bc = Arc::new(broadcaster::Broadcaster::new(
        &stream_cfg.id,
        runtime.effective_buffer_ms,
    ));
    register(&registry, bc.clone());

    state.register_stream(
        &stream_cfg.id,
        stream_cfg.display_name.clone(),
        &stream_cfg.codec,
        format!("{}", stream_cfg.sample_format),
        &stream_cfg.source,
        runtime.effective_buffer_ms,
        runtime.buffer_ms_overridden,
        runtime.effective_chunk_ms,
        runtime.chunk_ms_overridden,
        stream_cfg.idle_timeout_ms,
        stream_cfg.silence_on_idle,
    );

    let stream_id = stream_cfg.id.clone();
    let local_cancel = CancellationToken::new();
    let task_cancel = local_cancel.clone();
    let state2 = state.clone();
    let state3 = state.clone();
    let reg2 = registry.clone();

    let handle = tokio::spawn(async move {
        state2.set_stream_status(&stream_cfg.id, sonium_control::state::StreamStatus::Idle);
        tokio::select! {
            result = streamreader::run(bc, stream_cfg.clone(), state2, reg2, task_cancel.clone()) => {
                if let Err(e) = result {
                    warn!("[{}] Stream reader exited: {e}", stream_cfg.id);
                    state3.note_source_error(&stream_cfg.id, e.to_string());
                    state3.set_stream_status(&stream_cfg.id, sonium_control::state::StreamStatus::Error);
                } else {
                    state3.set_stream_status(&stream_cfg.id, sonium_control::state::StreamStatus::Idle);
                }
            }
            _ = task_cancel.cancelled() => {
                info!("[{}] Stream reader reloading", stream_cfg.id);
                state3.set_stream_status(&stream_cfg.id, sonium_control::state::StreamStatus::Idle);
            }
            _ = shutdown.cancelled() => {
                info!("[{}] Stream reader shutting down", stream_cfg.id);
                state3.set_stream_status(&stream_cfg.id, sonium_control::state::StreamStatus::Idle);
            }
        }
    });

    info!(stream = %stream_id, "Stream reader started");
    (local_cancel, handle)
}

/// Wait for SIGINT (Ctrl-C) or SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();

    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        ctrl_c.await.ok();
    }
}

#[cfg(test)]
mod cli_tests {
    use super::{
        new_registry, read_initial_admin_password, spawn_stream, Cli, StreamRuntimeConfig,
    };
    use clap::Parser;
    use std::io::Cursor;
    use std::sync::Arc;

    #[test]
    fn init_admin_is_a_valueless_stdin_flag() {
        let cli = Cli::try_parse_from(["sonium-server", "--init-admin"])
            .expect("the bootstrap flag must not require a password argument");
        assert!(cli.init_admin);
        assert!(
            Cli::try_parse_from(["sonium-server", "--init-admin", "plaintext-password"]).is_err()
        );
    }

    #[test]
    fn init_admin_password_is_read_from_stdin_without_retaining_newlines() {
        let password = read_initial_admin_password(Cursor::new(b"stdin-secret\r\n"))
            .expect("a non-empty stdin password must be accepted");

        assert_eq!(password, "stdin-secret");
    }

    #[test]
    fn check_config_is_a_valueless_validation_flag() {
        let cli = Cli::try_parse_from([
            "sonium-server",
            "--config",
            "existing.toml",
            "--check-config",
        ])
        .expect("the config validation flag must parse without a value");

        assert!(cli.check_config);
        assert!(!cli.init_admin);
    }

    #[tokio::test]
    async fn empty_source_never_announces_playing_before_first_frame_or_recovery() {
        use sonium_common::config::StreamSource;
        use sonium_control::state::StreamStatus;
        use sonium_control::{EventBus, ServerState};
        use tokio_util::sync::CancellationToken;

        let state = Arc::new(ServerState::new(
            Arc::new(EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let mut events = state.events().subscribe();
        let source_path =
            std::env::temp_dir().join(format!("sonium-empty-{}", uuid::Uuid::new_v4()));
        std::fs::write(&source_path, []).unwrap();
        let stream = StreamSource {
            id: "missing-source-status-test".into(),
            source: source_path.display().to_string(),
            codec: "pcm".into(),
            sample_format: sonium_common::SampleFormat::new(8_000, 16, 1),
            chunk_ms: Some(10),
            ..StreamSource::default()
        };
        let shutdown = CancellationToken::new();
        let (cancel, handle) = spawn_stream(
            stream,
            StreamRuntimeConfig {
                effective_buffer_ms: 200,
                buffer_ms_overridden: false,
                effective_chunk_ms: 10,
                chunk_ms_overridden: true,
            },
            new_registry(),
            state,
            shutdown,
        );

        let mut announced_playing = false;
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                .await
                .expect("missing source did not enter recovery")
                .unwrap();
            if let sonium_control::ws::Event::StreamStatus { status, .. } = event {
                if status == StreamStatus::Playing {
                    announced_playing = true;
                }
                if status == StreamStatus::Recovering {
                    break;
                }
            }
        }
        cancel.cancel();
        handle.await.unwrap();
        std::fs::remove_file(source_path).unwrap();

        assert!(
            !announced_playing,
            "a stream must not expose playing until the reader produces a frame"
        );
    }
}
