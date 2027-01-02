//! In-memory server state — clients, groups, streams.
//!
//! [`ServerState`] is the single source of truth for everything the web UI
//! and REST API read and modify.  It is stored in an `Arc<ServerState>` and
//! shared across all Tokio tasks.
//!
//! Every mutating operation emits a [`crate::ws::Event`] so connected browser
//! sessions stay in sync in real time, and (when a `PersistenceStore` is
//! provided) also saves to `sonium-state.json` so the state survives restarts.

use chrono::{DateTime, Utc};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use crate::announcement_scheduler::{
    AnnouncementClient, AnnouncementScheduler, SchedulerAdmission, SchedulerConfig, SchedulerEvents,
};
use crate::announcements::{
    AnnouncementAdmission, AnnouncementError, AnnouncementIntent, AnnouncementLifecycle,
    AnnouncementLimits, AnnouncementRecord, AnnouncementTransition,
};
use crate::health_history::HealthHistory;
use crate::media::{MediaSession, PlayMediaRequest};
use crate::metadata::StreamMetadata;
use crate::persistence::{
    PersistedClient, PersistedGroup, PersistedStream, PersistenceStore, SavedState,
};
use crate::playback::{NewPlayback, Playback, PlaybackEntry, PlaybackRequest};
use crate::ws::EventBus;
use sonium_common::config::validate_client_id;
use sonium_common::SoniumError;
use sonium_protocol::messages::{AnnouncementControlV1, EqBand, HealthReport};
use sonium_transport::TransportMode;
use std::cmp::Reverse;
use std::time::Instant;
use tokio::sync::broadcast;

/// More would only repeat the same.
const MAX_SOURCE_ERRORS: usize = 20;

// ── Client ────────────────────────────────────────────────────────────────

/// Runtime status of a connected client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientStatus {
    /// TCP connection is active and audio is flowing.
    Connected,
    /// TCP connection dropped; will be marked `Gone` after a timeout.
    Disconnected,
}

/// A client known to the server (either currently connected or recently seen).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    /// Stable unique ID sent in the `Hello` message.
    pub id: String,
    /// Human-readable hostname.
    pub hostname: String,
    /// Client application name (e.g. `"Sonium"`, `"Snapclient"`).
    pub client_name: String,
    /// Version of that application, as far as known.
    #[serde(default)]
    pub version: String,
    /// Operating system string.
    pub os: String,
    /// CPU architecture.
    pub arch: String,
    /// Remote socket address (IP:port of the TCP connection).
    pub remote_addr: String,
    /// Volume (0–100).
    pub volume: u8,
    /// Whether the client is muted.
    pub muted: bool,
    /// Extra latency offset in ms (for Bluetooth / HDMI compensation).
    pub latency_ms: i32,
    /// Group this client belongs to (empty string = default group).
    pub group_id: String,
    /// Connection status.
    pub status: ClientStatus,
    /// When the client last connected.
    pub connected_at: DateTime<Utc>,
    /// Protocol version reported in `Hello`.
    pub protocol_version: u32,
    /// Monotonic connection identity used to ignore stale session cleanup.
    #[serde(skip)]
    pub session_generation: u64,
    /// Optional operator-assigned display name (shown instead of hostname).
    #[serde(default)]
    pub display_name: Option<String>,
    /// Whether this client should send diagnostic health reports.
    #[serde(default)]
    pub observability_enabled: bool,
    /// Real-time health metrics.
    pub health: Option<HealthReport>,
    /// Last known NTP clock offset (ms) from health reports — used for group sync.
    #[serde(skip)]
    pub last_clock_offset_ms: Option<i32>,
    /// Playback this client plays instead of its group's stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_id: Option<String>,
    /// Speaker processing.
    #[serde(default)]
    pub dsp: crate::dsp::ClientDsp,
}

impl ClientInfo {
    pub fn is_connected(&self) -> bool {
        self.status == ClientStatus::Connected
    }

    /// The name to display in the UI — prefers `display_name` over `hostname`.
    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.hostname)
    }
}

// ── Group ─────────────────────────────────────────────────────────────────

/// A group of clients that all play the same stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    /// Unique identifier (auto-generated UUID).
    pub id: String,
    /// Display name shown in the web UI.
    pub name: String,
    /// The stream this group is playing.
    pub stream_id: String,
    /// Ordered list of client IDs in this group.
    pub client_ids: Vec<String>,
}

// ── Stream ───────────────────────────────────────────────────────────────

/// An active audio stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamInfo {
    pub id: String,
    pub display_name: Option<String>,
    pub codec: String,
    pub format: String,
    pub source: String,
    pub buffer_ms: u32,
    #[serde(default)]
    pub buffer_ms_overridden: bool,
    #[serde(default = "default_chunk_ms")]
    pub chunk_ms: u32,
    #[serde(default)]
    pub chunk_ms_overridden: bool,
    pub idle_timeout_ms: Option<u32>,
    pub silence_on_idle: bool,
    pub status: StreamStatus,
    /// Reopen progress while a file/FIFO source waits for its producer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<StreamRecovery>,
    /// What is playing, if a source or integration published it. Not persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<StreamMetadata>,
    /// Per-stream EQ bands (empty = flat).
    #[serde(default)]
    pub eq_bands: Vec<EqBand>,
    /// Whether the EQ is enabled for this stream.
    #[serde(default)]
    pub eq_enabled: bool,
    /// Carries a playback and disappears with it; not selectable as a source.
    #[serde(default)]
    pub temporary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamStatus {
    Playing,
    Idle,
    Recovering,
    Error,
}

/// Context for a file/FIFO source that is waiting to be reopened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRecovery {
    /// Number of consecutive reopen attempts since the reader last produced input.
    pub attempt: u32,
    /// Bounded delay before the next reopen attempt.
    pub retry_in_ms: u64,
}

/// Codec, format and source of a stream that has not been registered yet.
const UNKNOWN: &str = "Unknown";

fn default_chunk_ms() -> u32 {
    20
}

// ── Transport ─────────────────────────────────────────────────────────────

/// Runtime-mutable transport configuration held in [`ServerState`].
struct TransportState {
    mode: TransportMode,
    /// Server UDP port for RTP media (`0` = not configured).
    server_udp_port: u16,
}

type StreamStatusHook = dyn Fn(&str, StreamStatus, Option<StreamRecovery>) + Send + Sync + 'static;
type ClientRemovalHook = dyn Fn(&str, u64) + Send + Sync + 'static;

/// The settings of a stream that outlive a restart.
fn stream_settings(stream: &StreamInfo) -> PersistedStream {
    PersistedStream {
        id: stream.id.clone(),
        eq_bands: stream.eq_bands.clone(),
        eq_enabled: stream.eq_enabled,
    }
}

// ── ServerState ──────────────────────────────────────────────────────────

/// Thread-safe in-memory state shared between the audio server and the
/// control API.
///
/// Lock order: `clients` before `groups` before `announcements`.
pub struct ServerState {
    clients: RwLock<HashMap<String, ClientInfo>>,
    /// Serializes client replacement with deletion without holding either
    /// state lock across the other, avoiding the clients/groups lock inversion.
    client_lifecycle: Mutex<()>,
    max_known_clients: usize,
    client_removal_hook: RwLock<Option<Arc<ClientRemovalHook>>>,
    next_client_generation: AtomicU64,
    stream_status_hook: RwLock<Option<Arc<StreamStatusHook>>>,
    groups: RwLock<HashMap<String, Group>>,
    announcements: Mutex<AnnouncementScheduler>,
    announcement_controls: broadcast::Sender<AnnouncementControlV1>,
    streams: RwLock<HashMap<String, StreamInfo>>,
    /// Virtual stream id → the stream whose metadata it shows. Lock it before
    /// `streams`.
    metadata_follows: Mutex<HashMap<String, String>>,
    events: Arc<EventBus>,
    start_time: DateTime<Utc>,
    persistence: Option<Arc<PersistenceStore>>,
    /// Without the built-in ones.
    dsp_presets: RwLock<Vec<crate::dsp::DspPreset>>,
    meters: Arc<crate::meters::MeterHub>,
    health_history: Mutex<HealthHistory>,
    /// The last errors of every source.
    source_errors: Mutex<HashMap<String, VecDeque<(Instant, String)>>>,
    /// Held from taking a snapshot until it is on disk, so that concurrent
    /// changes cannot leave the older of two snapshots behind.
    persist_lock: Mutex<()>,
    /// Settings of streams that are not running (not registered yet, or
    /// missing from the current configuration), kept for when they return.
    saved_streams: Mutex<HashMap<String, PersistedStream>>,
    /// Active media transport configuration (runtime-mutable via control API).
    transport: parking_lot::Mutex<TransportState>,
    /// IANA timezone identifier for log timestamps and web UI display.
    timezone: parking_lot::RwLock<Option<String>>,
    /// Active one-shot media playbacks and per-client stream overrides.
    media: RwLock<MediaState>,
    /// Channel to the audio server's media worker (set at startup).
    media_backend: parking_lot::Mutex<Option<tokio::sync::mpsc::Sender<PlayMediaRequest>>>,
    /// Playbacks by ID. Lock before `clients`, whose `playback_id` is the route.
    playbacks: Mutex<HashMap<String, PlaybackEntry>>,
    playback_backend: Mutex<Option<tokio::sync::mpsc::Sender<PlaybackRequest>>>,
}

/// Runtime-only one-shot media state (never persisted).
#[derive(Default)]
struct MediaState {
    sessions: HashMap<String, MediaSession>,
    /// client_id → the media playback and temporary stream it receives.
    overrides: HashMap<String, MediaRoute>,
    /// Ducked (mixed) stream id → the music stream it is derived from.
    /// Switching between the two is seamless (same codec and timeline).
    duck_bases: HashMap<String, String>,
}

#[derive(Clone)]
struct MediaRoute {
    media_id: String,
    stream_id: String,
}

impl ServerState {
    pub fn new(
        events: Arc<EventBus>,
        persistence: Option<Arc<PersistenceStore>>,
        saved_clients: Vec<PersistedClient>,
        saved_streams: Vec<PersistedStream>,
    ) -> Self {
        Self::new_with_known_client_limit(events, persistence, saved_clients, saved_streams, 256)
    }

    /// Construct state with an explicit bound for remembered, disconnected clients.
    pub fn new_with_known_client_limit(
        events: Arc<EventBus>,
        persistence: Option<Arc<PersistenceStore>>,
        saved_clients: Vec<PersistedClient>,
        saved_streams: Vec<PersistedStream>,
        max_known_clients: usize,
    ) -> Self {
        let mut saved_clients: Vec<PersistedClient> = saved_clients
            .into_iter()
            .filter(|client| validate_client_id(&client.id).is_ok())
            .collect();
        saved_clients.sort_by_key(|client| Reverse(client.last_seen));
        saved_clients.truncate(max_known_clients);
        let mut groups = HashMap::new();
        let default_grp = Group {
            id: "default".into(),
            name: "Default".into(),
            stream_id: "default".into(),
            client_ids: vec![],
        };
        groups.insert("default".into(), default_grp);

        let saved_streams: HashMap<String, PersistedStream> = saved_streams
            .into_iter()
            .map(|stream| (stream.id.clone(), stream))
            .collect();

        // Placeholder for the default group until the real stream registers.
        let saved_default = saved_streams.get("default");
        let streams = HashMap::from([(
            "default".to_string(),
            StreamInfo {
                id: "default".into(),
                display_name: Some("Default Stream".into()),
                codec: UNKNOWN.into(),
                format: UNKNOWN.into(),
                source: UNKNOWN.into(),
                buffer_ms: 1000,
                buffer_ms_overridden: false,
                chunk_ms: 20,
                chunk_ms_overridden: false,
                idle_timeout_ms: None,
                silence_on_idle: false,
                status: StreamStatus::Idle,
                recovery: None,
                metadata: None,
                eq_bands: saved_default
                    .map(|s| s.eq_bands.clone())
                    .unwrap_or_default(),
                eq_enabled: saved_default.is_none_or(|s| s.eq_enabled),
                temporary: false,
            },
        )]);

        let mut announcements = AnnouncementScheduler::new(
            AnnouncementLimits::default(),
            groups.keys().cloned(),
            SchedulerConfig::default(),
        );
        announcements.set_group_clients(
            "default",
            saved_clients
                .iter()
                .filter(|client| client.group_id == "default")
                .map(|client| AnnouncementClient {
                    client_id: client.id.clone(),
                    generation: 0,
                }),
            Utc::now().timestamp_millis(),
        );
        let (announcement_controls, _) = broadcast::channel(256);

        Self {
            clients: RwLock::new(
                saved_clients
                    .iter()
                    .map(|c| {
                        (
                            c.id.clone(),
                            ClientInfo {
                                id: c.id.clone(),
                                hostname: c.hostname.clone(),
                                client_name: "Sonium".into(),
                                version: String::new(),
                                os: "unknown".into(),
                                arch: "unknown".into(),
                                remote_addr: "".into(),
                                volume: c.volume,
                                muted: c.muted,
                                latency_ms: c.latency_ms,
                                group_id: c.group_id.clone(),
                                status: ClientStatus::Disconnected,
                                connected_at: c.last_seen,
                                protocol_version: 0,
                                session_generation: 0,
                                display_name: c.display_name.clone(),
                                observability_enabled: c.observability_enabled,
                                health: None,
                                last_clock_offset_ms: None,
                                playback_id: None,
                                dsp: crate::dsp::ClientDsp::restore(c.dsp.as_ref()),
                            },
                        )
                    })
                    .collect(),
            ),
            client_lifecycle: Mutex::new(()),
            max_known_clients,
            client_removal_hook: RwLock::new(None),
            next_client_generation: AtomicU64::new(1),
            stream_status_hook: RwLock::new(None),
            groups: RwLock::new(groups),
            announcements: Mutex::new(announcements),
            announcement_controls,
            streams: RwLock::new(streams),
            events,
            start_time: Utc::now(),
            persistence,
            dsp_presets: RwLock::default(),
            meters: Arc::default(),
            health_history: Mutex::default(),
            source_errors: Mutex::default(),
            persist_lock: Mutex::new(()),
            saved_streams: Mutex::new(saved_streams),
            transport: parking_lot::Mutex::new(TransportState {
                mode: TransportMode::Tcp,
                server_udp_port: 0,
            }),
            timezone: parking_lot::RwLock::new(None),
            metadata_follows: Mutex::new(HashMap::new()),
            media: RwLock::new(MediaState::default()),
            media_backend: parking_lot::Mutex::new(None),
            playbacks: Mutex::new(HashMap::new()),
            playback_backend: Mutex::new(None),
        }
    }

    /// Register cleanup for client-labelled resources owned by the server binary.
    pub fn set_client_removal_hook(&self, hook: Arc<ClientRemovalHook>) {
        *self.client_removal_hook.write() = Some(hook);
    }

    fn notify_client_removed(&self, id: &str, generation: u64) {
        if let Some(hook) = self.client_removal_hook.read().clone() {
            hook(id, generation);
        }
    }

    /// Register synchronization for stream-labelled resources owned by the
    /// server binary, such as Prometheus gauges.
    pub fn set_stream_status_hook(&self, hook: Arc<StreamStatusHook>) {
        *self.stream_status_hook.write() = Some(hook);
    }

    fn notify_stream_status(
        &self,
        id: &str,
        status: StreamStatus,
        recovery: Option<StreamRecovery>,
    ) {
        if let Some(hook) = self.stream_status_hook.read().clone() {
            hook(id, status, recovery);
        }
    }

    /// Set the timezone identifier.
    pub fn set_timezone(&self, tz: Option<String>) {
        *self.timezone.write() = tz;
    }

    /// Get the timezone identifier.
    pub fn timezone(&self) -> Option<String> {
        self.timezone.read().clone()
    }

    /// Restore persisted groups (call before accepting any client connections).
    pub fn restore_groups(&self, persisted: Vec<PersistedGroup>) {
        let group_ids: Vec<String> = {
            let mut clients = self.clients.write();
            let mut groups = self.groups.write();
            for pg in persisted {
                self.announcements.lock().add_group(pg.id.clone());
                // The default group always exists, but its name and stream
                // are the operator's to change.
                let group = groups.entry(pg.id.clone()).or_insert_with(|| Group {
                    id: pg.id,
                    name: String::new(),
                    stream_id: String::new(),
                    client_ids: vec![],
                });
                group.name = pg.name;
                group.stream_id = pg.stream_id;
            }
            for client in clients.values_mut() {
                if !groups.contains_key(&client.group_id) {
                    client.group_id = "default".into();
                }
                if let Some(group) = groups.get_mut(&client.group_id) {
                    if !group.client_ids.contains(&client.id) {
                        group.client_ids.push(client.id.clone());
                    }
                }
            }
            groups.keys().cloned().collect()
        };
        let now_ms = Utc::now().timestamp_millis();
        for group_id in group_ids {
            self.reconcile_announcement_group(&group_id, now_ms);
        }
    }

    // ── Internal helpers ──────────────────────────────────────────────────

    fn persist(&self) {
        let Some(store) = &self.persistence else {
            return;
        };
        let _saving = self.persist_lock.lock();
        let groups: Vec<PersistedGroup> = self
            .groups
            .read()
            .values()
            .map(|g| PersistedGroup {
                id: g.id.clone(),
                name: g.name.clone(),
                stream_id: g.stream_id.clone(),
            })
            .collect();
        let clients: Vec<PersistedClient> = self
            .clients
            .read()
            .values()
            .map(|c| PersistedClient {
                id: c.id.clone(),
                hostname: c.hostname.clone(),
                display_name: c.display_name.clone(),
                volume: c.volume,
                muted: c.muted,
                latency_ms: c.latency_ms,
                observability_enabled: c.observability_enabled,
                dsp: c.dsp.to_persisted(),
                group_id: c.group_id.clone(),
                // Once disconnected, `connected_at` is when that happened.
                last_seen: if c.is_connected() {
                    Utc::now()
                } else {
                    c.connected_at
                },
            })
            .collect();
        let mut streams: HashMap<String, PersistedStream> = self.saved_streams.lock().clone();
        for s in self.streams.read().values().filter(|s| !s.temporary) {
            streams.insert(s.id.clone(), stream_settings(s));
        }
        let streams: Vec<PersistedStream> = streams.into_values().collect();

        store.save(&SavedState {
            groups,
            clients,
            streams,
            dsp_presets: self.dsp_presets.read().clone(),
        });
    }

    fn announcement_clients_in_group(&self, group_id: &str) -> Vec<AnnouncementClient> {
        self.clients
            .read()
            .values()
            .filter(|client| client.group_id == group_id)
            .map(|client| AnnouncementClient {
                client_id: client.id.clone(),
                generation: client.session_generation,
            })
            .collect()
    }

    fn reconcile_announcement_group(&self, group_id: &str, now_ms: i64) {
        let clients = self.announcement_clients_in_group(group_id);
        let events = self
            .announcements
            .lock()
            .set_group_clients(group_id, clients, now_ms);
        self.emit_announcement_events(events);
    }

    // ── Client CRUD ───────────────────────────────────────────────────────

    /// Register a newly connected client, restoring persisted settings if available.
    #[allow(clippy::too_many_arguments)]
    pub fn client_connected(
        &self,
        id: impl Into<String>,
        hostname: impl Into<String>,
        client_name: impl Into<String>,
        os: impl Into<String>,
        arch: impl Into<String>,
        addr: SocketAddr,
        protocol_version: u32,
    ) {
        let _ =
            self.try_client_connected(id, hostname, client_name, os, arch, addr, protocol_version);
    }

    /// Atomically admit a client without replacing an active session.
    #[allow(clippy::too_many_arguments)]
    pub fn try_client_connected(
        &self,
        id: impl Into<String>,
        hostname: impl Into<String>,
        client_name: impl Into<String>,
        os: impl Into<String>,
        arch: impl Into<String>,
        addr: SocketAddr,
        protocol_version: u32,
    ) -> Result<u64, SoniumError> {
        let id = id.into();
        validate_client_id(&id)?;
        let _lifecycle = self.client_lifecycle.lock();
        let hostname = hostname.into();

        let (info, evicted) = {
            let mut clients = self.clients.write();
            let mut groups = self.groups.write();
            let existing = clients.get(&id).cloned();
            if existing.as_ref().is_some_and(ClientInfo::is_connected) {
                return Err(SoniumError::Protocol(
                    "client ID already has an active session".into(),
                ));
            }

            let evicted = if existing.is_none() && clients.len() >= self.max_known_clients {
                let lru_id = clients
                    .values()
                    .filter(|client| !client.is_connected())
                    .min_by_key(|client| client.connected_at)
                    .map(|client| client.id.clone())
                    .ok_or_else(|| {
                        SoniumError::Protocol(
                            "maximum known clients reached with no disconnected client to evict"
                                .into(),
                        )
                    })?;
                clients.remove(&lru_id)
            } else {
                None
            };

            // The live registry already contains every retained startup entry.
            // Once an entry is evicted or explicitly deleted, its old snapshot
            // must not remain as a second restoration source.
            let playback_id = existing.as_ref().and_then(|c| c.playback_id.clone());
            // Whether it can process audio is up to the program that connects now.
            let dsp = crate::dsp::ClientDsp {
                supported: false,
                report: None,
                ..existing.as_ref().map(|c| c.dsp.clone()).unwrap_or_default()
            };
            let (volume, muted, latency_ms, group_id, display_name, observability_enabled) =
                if let Some(client) = existing {
                    (
                        client.volume,
                        client.muted,
                        client.latency_ms,
                        client.group_id,
                        client.display_name,
                        client.observability_enabled,
                    )
                } else {
                    (100, false, 0, "default".into(), None, false)
                };
            let group_id = if groups.contains_key(&group_id) {
                group_id
            } else {
                "default".into()
            };

            let session_generation = self.next_client_generation.fetch_add(1, Ordering::Relaxed);
            let info = ClientInfo {
                id: id.clone(),
                hostname: hostname.clone(),
                client_name: client_name.into(),
                version: String::new(),
                os: os.into(),
                arch: arch.into(),
                remote_addr: addr.to_string(),
                volume,
                muted,
                latency_ms,
                group_id,
                status: ClientStatus::Connected,
                connected_at: Utc::now(),
                protocol_version,
                session_generation,
                display_name,
                observability_enabled,
                health: None,
                last_clock_offset_ms: None,
                playback_id,
                dsp,
            };
            clients.insert(id.clone(), info.clone());

            // Drop stale memberships, then join the (restored) group.
            for group in groups.values_mut() {
                group.client_ids.retain(|cid| {
                    cid != &id && evicted.as_ref().is_none_or(|evicted| cid != &evicted.id)
                });
            }
            if let Some(group) = groups.get_mut(&info.group_id) {
                group.client_ids.push(id.clone());
            }
            (info, evicted)
        };

        let now_ms = Utc::now().timestamp_millis();
        self.reconcile_announcement_group(&info.group_id, now_ms);
        if let Some(evicted) = &evicted {
            if evicted.group_id != info.group_id {
                self.reconcile_announcement_group(&evicted.group_id, now_ms);
            }
        }

        if let Some(evicted) = evicted {
            self.release_playback_clients(std::slice::from_ref(&evicted.id));
            self.events.emit(crate::ws::Event::ClientDeleted {
                client_id: evicted.id.clone(),
            });
            self.health_history.lock().forget(&evicted.id);
            self.notify_client_removed(&evicted.id, evicted.session_generation);
        }
        self.health_history.lock().connected(&id, Instant::now());
        let session_generation = info.session_generation;
        self.events
            .emit(crate::ws::Event::ClientConnected { client: info });
        self.persist();
        Ok(session_generation)
    }

    /// Mark a client as disconnected (keeps history in the registry).
    pub fn client_disconnected(&self, id: &str) {
        let generation = self
            .clients
            .read()
            .get(id)
            .map(|client| client.session_generation);
        if let Some(generation) = generation {
            self.client_disconnected_generation(id, generation);
        }
    }

    /// Mark only the matching admitted session as disconnected.
    ///
    /// The metric cleanup hook runs after releasing the state lock; its
    /// generation lets the metric registry ignore stale cleanup after a
    /// reconnect.
    pub fn client_disconnected_generation(&self, id: &str, generation: u64) -> bool {
        let disconnected = {
            let mut clients = self.clients.write();
            let Some(client) = clients.get_mut(id) else {
                return false;
            };
            if client.session_generation != generation || !client.is_connected() {
                return false;
            }
            client.status = ClientStatus::Disconnected;
            client.connected_at = Utc::now();
            client.dsp.report = None;
            true
        };
        if disconnected {
            self.events.emit(crate::ws::Event::ClientDisconnected {
                client_id: id.into(),
            });
            self.notify_client_removed(id, generation);
            self.persist();
        }
        disconnected
    }

    /// Permanently remove a disconnected client from the registry.
    /// Returns `false` if the client is not found or is still connected.
    pub fn delete_client(&self, client_id: &str) -> bool {
        let _lifecycle = self.client_lifecycle.lock();
        let info = {
            let mut clients = self.clients.write();
            match clients.get(client_id) {
                None => return false,
                Some(c) if c.is_connected() => return false,
                _ => {}
            }
            let info = clients.remove(client_id).expect("client was checked above");
            if let Some(g) = self.groups.write().get_mut(&info.group_id) {
                g.client_ids.retain(|id| id != client_id);
            }
            info
        };
        self.release_playback_clients(std::slice::from_ref(&info.id));
        self.reconcile_announcement_group(&info.group_id, Utc::now().timestamp_millis());
        // Emit while reconnects are still excluded so an old ClientDeleted
        // event can never arrive after the replacement ClientConnected event.
        self.events.emit(crate::ws::Event::ClientDeleted {
            client_id: client_id.into(),
        });
        self.health_history.lock().forget(client_id);
        self.notify_client_removed(client_id, info.session_generation);
        self.persist();
        true
    }

    /// Update volume and/or mute for a client, push event, return the new state.
    pub fn set_volume(&self, client_id: &str, volume: u8, muted: bool) -> Option<(u8, bool)> {
        let mut clients = self.clients.write();
        let c = clients.get_mut(client_id)?;
        c.volume = volume;
        c.muted = muted;
        self.events.emit(crate::ws::Event::VolumeChanged {
            client_id: client_id.into(),
            volume,
            muted,
        });
        drop(clients);
        self.persist();
        Some((volume, muted))
    }

    /// Update the latency offset for a client.
    pub fn set_latency(&self, client_id: &str, latency_ms: i32) -> bool {
        let mut clients = self.clients.write();
        if let Some(c) = clients.get_mut(client_id) {
            c.latency_ms = latency_ms;
            self.events.emit(crate::ws::Event::LatencyChanged {
                client_id: client_id.into(),
                latency_ms,
            });
            drop(clients);
            self.persist();
            true
        } else {
            false
        }
    }

    fn change_client_dsp(
        &self,
        client_id: &str,
        change: impl FnOnce(&mut crate::dsp::ClientDsp),
    ) -> Option<crate::dsp::ClientDsp> {
        let mut clients = self.clients.write();
        let client = clients.get_mut(client_id)?;
        let before = client.dsp.clone();
        change(&mut client.dsp);
        let dsp = client.dsp.clone();
        if dsp != before {
            self.events.emit(crate::ws::Event::ClientDspChanged {
                client_id: client_id.into(),
                dsp: dsp.clone(),
            });
        }
        Some(dsp)
    }

    /// Change the speaker processing of a client. Returns `None` for an unknown client.
    ///
    /// The settings must have passed `DspSettings::validate`.
    pub fn set_client_dsp(
        &self,
        client_id: &str,
        enabled: bool,
        settings: sonium_protocol::messages::DspSettings,
    ) -> Option<crate::dsp::ClientDsp> {
        let dsp = self.change_client_dsp(client_id, |dsp| {
            dsp.enabled = enabled;
            dsp.settings = Arc::new(settings);
            dsp.revision += 1;
        })?;
        self.persist();
        Some(dsp)
    }

    /// The client that just connected announced which processing it supports.
    pub fn set_client_dsp_version(&self, client_id: &str, version: u32) {
        self.change_client_dsp(client_id, |dsp| dsp.supported = version > 0);
    }

    /// The client reported what its processing does to the timing. Returns `false` if that is
    /// about settings that have changed since; another report follows then.
    pub fn report_client_dsp(
        &self,
        client_id: &str,
        report: &sonium_protocol::messages::DspReport,
    ) -> bool {
        let mut current = false;
        self.change_client_dsp(client_id, |dsp| {
            current = dsp.revision == report.revision;
            if current {
                dsp.report = Some(report.clone());
            }
        });
        current
    }

    /// Live levels of the speaker processing.
    pub fn meters(&self) -> &Arc<crate::meters::MeterHub> {
        &self.meters
    }

    /// Call before accepting connections.
    pub fn restore_dsp_presets(&self, saved: Vec<crate::dsp::DspPreset>) {
        *self.dsp_presets.write() = saved;
    }

    /// The built-in presets, followed by those of the users.
    pub fn dsp_presets(&self) -> Vec<crate::dsp::DspPreset> {
        let mut presets = crate::dsp::DspPreset::builtin();
        presets.extend(self.dsp_presets.read().iter().cloned());
        presets
    }

    /// Save a sound under a name. Another one with this name is replaced.
    pub fn save_dsp_preset(
        &self,
        name: &str,
        settings: sonium_protocol::messages::DspSettings,
    ) -> Result<crate::dsp::DspPreset, String> {
        let mut preset = crate::dsp::DspPreset::new(name, settings)?;
        {
            let mut presets = self.dsp_presets.write();
            if let Some(old) = presets.iter_mut().find(|p| p.is_called(&preset.name)) {
                preset.id.clone_from(&old.id);
                *old = preset.clone();
            } else if presets.len() >= crate::dsp::MAX_PRESETS {
                return Err(format!(
                    "there are already {} presets",
                    crate::dsp::MAX_PRESETS
                ));
            } else {
                presets.push(preset.clone());
            }
        }
        self.persist();
        Ok(preset)
    }

    /// Returns `false` for an unknown or built-in preset.
    pub fn delete_dsp_preset(&self, id: &str) -> bool {
        let deleted = {
            let mut presets = self.dsp_presets.write();
            let before = presets.len();
            presets.retain(|p| p.id != id);
            presets.len() < before
        };
        if deleted {
            self.persist();
        }
        deleted
    }

    /// Enable or disable diagnostic health reporting for a client.
    pub fn set_client_observability(&self, client_id: &str, enabled: bool) -> bool {
        let mut clients = self.clients.write();
        if let Some(c) = clients.get_mut(client_id) {
            c.observability_enabled = enabled;
            if !enabled {
                c.health = None;
            }
            self.events
                .emit(crate::ws::Event::ClientObservabilityChanged {
                    client_id: client_id.into(),
                    enabled,
                });
            drop(clients);
            self.persist();
            true
        } else {
            false
        }
    }

    /// Update the EQ bands for a stream and push to connected sessions.
    pub fn set_eq(&self, stream_id: &str, eq_bands: Vec<EqBand>, enabled: bool) -> bool {
        let mut streams = self.streams.write();
        if let Some(s) = streams.get_mut(stream_id) {
            s.eq_bands = eq_bands.clone();
            s.eq_enabled = enabled;
            self.events.emit(crate::ws::Event::StreamEqChanged {
                stream_id: stream_id.into(),
                eq_bands,
                enabled,
            });
            drop(streams);
            self.persist();
            true
        } else {
            false
        }
    }

    /// Read the EQ bands for a stream.
    pub fn get_stream_eq(&self, stream_id: &str) -> Option<(Vec<EqBand>, bool)> {
        self.streams
            .read()
            .get(stream_id)
            .map(|s| (s.eq_bands.clone(), s.eq_enabled))
    }

    /// Set an operator-assigned display name for a client.
    pub fn set_client_name(&self, client_id: &str, display_name: Option<String>) -> bool {
        let display_name = display_name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let mut clients = self.clients.write();
        if let Some(c) = clients.get_mut(client_id) {
            c.display_name = display_name.clone();
            self.events.emit(crate::ws::Event::ClientRenamed {
                client_id: client_id.into(),
                display_name: display_name.unwrap_or_default(),
            });
            drop(clients);
            self.persist();
            true
        } else {
            false
        }
    }

    /// What speakers reported in the last minutes.
    pub fn health_history(&self) -> parking_lot::MutexGuard<'_, HealthHistory> {
        self.health_history.lock()
    }

    /// Remember why a source does not work.
    pub fn note_source_error(&self, stream_id: &str, error: impl Into<String>) {
        let mut errors = self.source_errors.lock();
        let errors = errors.entry(stream_id.to_owned()).or_default();
        errors.push_back((Instant::now(), error.into()));
        if errors.len() > MAX_SOURCE_ERRORS {
            errors.pop_front();
        }
    }

    pub fn source_errors(&self, stream_id: &str, since: Option<Instant>) -> Vec<String> {
        let errors = self.source_errors.lock();
        let errors = errors.get(stream_id).into_iter().flatten();
        errors
            .filter(|(at, _)| since.is_none_or(|since| *at >= since))
            .map(|(_, error)| error.clone())
            .collect()
    }

    pub fn set_client_version(&self, client_id: &str, version: String) {
        if let Some(client) = self.clients.write().get_mut(client_id) {
            client.version = version;
        }
    }

    /// Update health metrics for a client and push to UI.
    pub fn set_client_health(&self, client_id: &str, health: HealthReport) -> bool {
        self.set_client_health_at(client_id, health, Instant::now())
    }

    /// Like [`Self::set_client_health`], for a report that arrived at this time.
    pub fn set_client_health_at(
        &self,
        client_id: &str,
        health: HealthReport,
        now: Instant,
    ) -> bool {
        let stream_id = self.client_music_stream_id(client_id).filter(|id| {
            let streams = self.streams.read();
            let status = streams.get(id).map(|stream| &stream.status);
            status.is_some_and(|status| *status == StreamStatus::Playing)
        });
        self.health_history
            .lock()
            .record(client_id, stream_id.as_deref(), &health, now);
        let mut clients = self.clients.write();
        if let Some(c) = clients.get_mut(client_id) {
            c.health = Some(health.clone());
            self.events.emit(crate::ws::Event::ClientHealth {
                client_id: client_id.into(),
                health,
            });
            true
        } else {
            false
        }
    }

    /// Store the last clock offset (ms) from a health report — used for group sync.
    pub fn set_client_clock_offset(&self, client_id: &str, offset_ms: i32) -> bool {
        let mut clients = self.clients.write();
        if let Some(c) = clients.get_mut(client_id) {
            c.last_clock_offset_ms = Some(offset_ms);
            true
        } else {
            false
        }
    }

    /// Calculate the median clock offset (µs) for all connected clients in a group.
    /// Returns `None` if fewer than 2 connected clients have reported an offset
    /// (group sync is pointless with a single client).
    pub fn group_median_clock_offset_us(&self, group_id: &str) -> Option<i64> {
        let clients = self.clients.read();
        let groups = self.groups.read();
        let group = groups.get(group_id)?;
        let mut offsets: Vec<i64> = group
            .client_ids
            .iter()
            .filter_map(|cid| {
                let c = clients.get(cid)?;
                if c.is_connected() {
                    c.last_clock_offset_ms.map(|ms| ms as i64 * 1000)
                } else {
                    None
                }
            })
            .collect();
        if offsets.len() < 2 {
            return None;
        }
        offsets.sort_unstable();
        let mid = offsets.len() / 2;
        if offsets.len().is_multiple_of(2) {
            Some((offsets[mid - 1] + offsets[mid]) / 2)
        } else {
            Some(offsets[mid])
        }
    }

    /// Move a client to a different group.
    pub fn set_client_group(&self, client_id: &str, group_id: &str) -> bool {
        let mut clients = self.clients.write();
        let mut groups = self.groups.write();

        let client = match clients.get_mut(client_id) {
            Some(c) => c,
            None => return false,
        };
        if !groups.contains_key(group_id) {
            return false;
        }
        if client.group_id == group_id {
            return true;
        }
        let old_group_id = client.group_id.clone();

        // Remove from old group
        if let Some(old_grp) = groups.get_mut(&client.group_id) {
            old_grp.client_ids.retain(|id| id != client_id);
        }
        // Add to new group
        if let Some(new_grp) = groups.get_mut(group_id) {
            if !new_grp.client_ids.contains(&client_id.to_string()) {
                new_grp.client_ids.push(client_id.into());
            }
        }
        client.group_id = group_id.into();
        drop(clients);
        drop(groups);
        let now_ms = Utc::now().timestamp_millis();
        self.reconcile_announcement_group(&old_group_id, now_ms);
        self.reconcile_announcement_group(group_id, now_ms);
        self.events.emit(crate::ws::Event::ClientGroupChanged {
            client_id: client_id.into(),
            group_id: group_id.into(),
        });
        self.persist();
        true
    }

    // ── Group CRUD ────────────────────────────────────────────────────────

    /// Create a new group and return its generated ID.
    pub fn create_group(&self, name: impl Into<String>, stream_id: impl Into<String>) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let grp = Group {
            id: id.clone(),
            name: name.into(),
            stream_id: stream_id.into(),
            client_ids: vec![],
        };
        self.groups.write().insert(id.clone(), grp.clone());
        self.announcements.lock().add_group(id.clone());
        self.events
            .emit(crate::ws::Event::GroupCreated { group: grp });
        self.persist();
        id
    }

    /// Delete a group; clients in the group are moved to "default".
    pub fn delete_group(&self, group_id: &str) -> bool {
        if group_id == "default" {
            return false;
        }
        let moved: Vec<String> = {
            let mut clients = self.clients.write();
            let mut groups = self.groups.write();
            if groups.remove(group_id).is_none() {
                return false;
            }
            let moved: Vec<String> = clients
                .values_mut()
                .filter(|client| client.group_id == group_id)
                .map(|client| {
                    client.group_id = "default".into();
                    client.id.clone()
                })
                .collect();
            if let Some(default) = groups.get_mut("default") {
                default.client_ids.extend(moved.iter().cloned());
            }
            moved
        };

        let now_ms = Utc::now().timestamp_millis();
        let events = self.announcements.lock().remove_group(group_id, now_ms);
        self.emit_announcement_events(events);
        self.reconcile_announcement_group("default", now_ms);
        // Each member's session switches stream on its own move.
        for client_id in moved {
            self.events.emit(crate::ws::Event::ClientGroupChanged {
                client_id,
                group_id: "default".into(),
            });
        }
        self.events.emit(crate::ws::Event::GroupDeleted {
            group_id: group_id.into(),
        });
        self.persist();
        true
    }

    /// Rename a group.  Returns `false` if the group is not found.
    pub fn rename_group(&self, group_id: &str, new_name: impl Into<String>) -> bool {
        let mut groups = self.groups.write();
        if let Some(g) = groups.get_mut(group_id) {
            let name = new_name.into();
            g.name = name.clone();
            self.events.emit(crate::ws::Event::GroupRenamed {
                group_id: group_id.into(),
                name,
            });
            drop(groups);
            self.persist();
            true
        } else {
            false
        }
    }

    /// Change which stream a group is playing.
    pub fn set_group_stream(&self, group_id: &str, stream_id: &str) -> bool {
        let mut groups = self.groups.write();
        if !matches!(self.streams.read().get(stream_id), Some(s) if !s.temporary) {
            return false;
        }
        if let Some(g) = groups.get_mut(group_id) {
            g.stream_id = stream_id.into();
            let members = g.client_ids.clone();
            drop(groups);
            // Picking a source explicitly interrupts any announcement or
            // playback on this group.
            self.release_media_clients(&members);
            self.release_playback_clients(&members);
            self.events.emit(crate::ws::Event::GroupStreamChanged {
                group_id: group_id.into(),
                stream_id: stream_id.into(),
            });
            self.persist();
            true
        } else {
            false
        }
    }

    // ── Stream management ─────────────────────────────────────────────────

    pub fn set_stream_status(&self, stream_id: &str, status: StreamStatus) {
        let mut streams = self.streams.write();
        if let Some(s) = streams.get_mut(stream_id) {
            if status != StreamStatus::Recovering {
                s.recovery = None;
            }
            s.status = status.clone();
            self.events.emit(crate::ws::Event::StreamStatus {
                stream_id: stream_id.into(),
                status: status.clone(),
                recovery: None,
            });
            drop(streams);
            self.notify_stream_status(stream_id, status, None);
        }
    }

    /// Publish what a stream is playing, or `None` when that is no longer
    /// known. Streams following it change too. `false` for an unknown stream.
    pub fn set_stream_metadata(&self, stream_id: &str, metadata: Option<StreamMetadata>) -> bool {
        let follows = self.metadata_follows.lock();
        self.apply_stream_metadata(&follows, stream_id, metadata)
    }

    /// Make a virtual stream show the metadata of the source it is forwarding.
    pub fn follow_stream_metadata(&self, stream_id: &str, source_id: &str) {
        let mut follows = self.metadata_follows.lock();
        follows.insert(stream_id.into(), source_id.into());
        let metadata = self
            .streams
            .read()
            .get(source_id)
            .and_then(|s| s.metadata.clone());
        self.apply_stream_metadata(&follows, stream_id, metadata);
    }

    fn forget_stream_metadata(&self, stream_id: &str) {
        let mut follows = self.metadata_follows.lock();
        follows.remove(stream_id);
        self.apply_stream_metadata(&follows, stream_id, None);
    }

    fn apply_stream_metadata(
        &self,
        follows: &HashMap<String, String>,
        stream_id: &str,
        metadata: Option<StreamMetadata>,
    ) -> bool {
        let mut streams = self.streams.write();
        if !streams.contains_key(stream_id) {
            return false;
        }
        let mut targets = vec![stream_id];
        let mut next = 0;
        while let Some(source) = targets.get(next).copied() {
            next += 1;
            for (follower, followed) in follows {
                if followed == source && !targets.contains(&follower.as_str()) {
                    targets.push(follower);
                }
            }
        }
        for id in targets {
            let Some(stream) = streams.get_mut(id) else {
                continue;
            };
            if stream.metadata == metadata {
                continue;
            }
            stream.metadata = metadata.clone();
            self.events.emit(crate::ws::Event::StreamMetadata {
                stream_id: id.into(),
                metadata: metadata.clone(),
            });
        }
        true
    }

    /// Mark a source as awaiting a reopen, with operator-visible retry context.
    pub fn set_stream_recovering(&self, stream_id: &str, attempt: u32, retry_in_ms: u64) {
        let mut streams = self.streams.write();
        if let Some(s) = streams.get_mut(stream_id) {
            s.status = StreamStatus::Recovering;
            let recovery = StreamRecovery {
                attempt,
                retry_in_ms,
            };
            s.recovery = Some(recovery.clone());
            self.events.emit(crate::ws::Event::StreamStatus {
                stream_id: stream_id.into(),
                status: StreamStatus::Recovering,
                recovery: Some(recovery.clone()),
            });
            drop(streams);
            self.notify_stream_status(stream_id, StreamStatus::Recovering, Some(recovery));
        }
    }

    // ── Read access ───────────────────────────────────────────────────────

    pub fn all_clients(&self) -> Vec<ClientInfo> {
        self.clients.read().values().cloned().collect()
    }

    pub fn connected_clients(&self) -> Vec<ClientInfo> {
        self.clients
            .read()
            .values()
            .filter(|c| c.is_connected())
            .cloned()
            .collect()
    }

    /// Fast accessor for volume/mute — avoids cloning the full `ClientInfo`.
    pub fn get_volume(&self, client_id: &str) -> Option<(u8, bool)> {
        let clients = self.clients.read();
        clients.get(client_id).map(|c| (c.volume, c.muted))
    }

    pub fn get_client(&self, id: &str) -> Option<ClientInfo> {
        self.clients.read().get(id).cloned()
    }

    pub fn all_groups(&self) -> Vec<Group> {
        self.groups.read().values().cloned().collect()
    }

    // ── Announcements ─────────────────────────────────────────────────────

    /// Admit a bounded, idempotent announcement intent and broadcast its
    /// initial lifecycle state to authenticated WebSocket observers.
    pub fn admit_announcement(
        &self,
        intent: AnnouncementIntent,
        now_ms: i64,
    ) -> Result<AnnouncementAdmission, AnnouncementError> {
        for group_id in &intent.target_groups {
            self.reconcile_announcement_group(group_id, now_ms);
        }
        let SchedulerAdmission { admission, events } =
            self.announcements.lock().admit(intent, now_ms)?;
        self.emit_announcement_events(events);
        Ok(admission)
    }

    pub fn acknowledge_announcement(
        &self,
        id: &str,
        group_id: &str,
        lifecycle: AnnouncementLifecycle,
    ) -> Result<(), AnnouncementError> {
        self.acknowledge_announcement_at(id, group_id, lifecycle, Utc::now().timestamp_millis())
    }

    pub fn acknowledge_announcement_at(
        &self,
        id: &str,
        group_id: &str,
        lifecycle: AnnouncementLifecycle,
        now_ms: i64,
    ) -> Result<(), AnnouncementError> {
        let events = self
            .announcements
            .lock()
            .acknowledge(id, group_id, lifecycle, now_ms)?;
        self.emit_announcement_events(events);
        Ok(())
    }

    pub fn acknowledge_announcement_client_at(
        &self,
        id: &str,
        group_id: &str,
        client_id: &str,
        generation: u64,
        lifecycle: AnnouncementLifecycle,
        now_ms: i64,
    ) -> Result<(), AnnouncementError> {
        let events = self.announcements.lock().acknowledge_client(
            id,
            group_id,
            &AnnouncementClient {
                client_id: client_id.into(),
                generation,
            },
            lifecycle,
            now_ms,
        )?;
        self.emit_announcement_events(events);
        Ok(())
    }

    pub fn cancel_announcement(&self, id: &str) -> Result<(), AnnouncementError> {
        let events = self
            .announcements
            .lock()
            .cancel(id, Utc::now().timestamp_millis())?;
        self.emit_announcement_events(events);
        Ok(())
    }

    pub fn expire_announcements(&self, now_ms: i64) {
        let events = self.announcements.lock().tick(now_ms);
        self.emit_announcement_events(events);
    }

    pub fn all_announcements(&self) -> Vec<AnnouncementRecord> {
        self.announcements.lock().records()
    }

    /// Subscribe a media session to bounded announcement controls.  Browser
    /// lifecycle events remain on the existing EventBus and do not consume
    /// this channel.
    pub fn subscribe_announcement_controls(&self) -> broadcast::Receiver<AnnouncementControlV1> {
        self.announcement_controls.subscribe()
    }

    pub fn pending_announcement_control(&self, group_id: &str) -> Option<AnnouncementControlV1> {
        self.announcements.lock().pending_control(group_id)
    }

    fn emit_announcement_events(&self, events: SchedulerEvents) {
        self.emit_announcement_transitions(events.transitions);
        for control in events.controls {
            let _ = self.announcement_controls.send(control);
        }
    }

    fn emit_announcement_transitions(&self, transitions: Vec<AnnouncementTransition>) {
        for transition in transitions {
            self.events.emit(crate::ws::Event::AnnouncementLifecycle {
                announcement_id: transition.announcement_id,
                group_id: transition.group_id,
                lifecycle: transition.lifecycle,
                resume: transition.resume,
            });
        }
    }

    pub fn get_group(&self, id: &str) -> Option<Group> {
        self.groups.read().get(id).cloned()
    }

    /// Returns the stream a client should currently receive: an active
    /// one-shot media override, otherwise its group's stream.
    pub fn client_stream_id(&self, client_id: &str) -> Option<String> {
        if let Some(route) = self.media.read().overrides.get(client_id) {
            return Some(route.stream_id.clone());
        }
        self.client_music_stream_id(client_id)
    }

    /// The music of a client, ignoring announcements: its playback, else the
    /// stream of its group.
    pub fn client_music_stream_id(&self, client_id: &str) -> Option<String> {
        if let Some(playback_id) = &self.clients.read().get(client_id)?.playback_id {
            return Some(playback_id.clone());
        }
        self.client_group_stream_id(client_id)
    }

    /// Returns the stream_id assigned to a client's group (ignoring overrides).
    pub fn client_group_stream_id(&self, client_id: &str) -> Option<String> {
        let group_id = self.clients.read().get(client_id)?.group_id.clone();
        let stream_id = self.groups.read().get(&group_id)?.stream_id.clone();
        Some(stream_id)
    }

    /// Volume/mute to send to a client, honouring a temporary media volume.
    pub fn effective_volume(&self, client_id: &str) -> Option<(u8, bool)> {
        {
            let media = self.media.read();
            if let Some(volume) = media
                .overrides
                .get(client_id)
                .and_then(|route| media.sessions.get(&route.media_id))
                .and_then(|s| s.volume)
            {
                return Some((volume, false));
            }
        }
        self.get_volume(client_id)
    }

    // ── One-shot media ────────────────────────────────────────────────────

    /// Install the audio server's media worker channel.
    pub fn set_media_backend(&self, tx: tokio::sync::mpsc::Sender<PlayMediaRequest>) {
        *self.media_backend.lock() = Some(tx);
    }

    /// Channel to the media worker, if the audio server provides one.
    pub fn media_backend(&self) -> Option<tokio::sync::mpsc::Sender<PlayMediaRequest>> {
        self.media_backend.lock().clone()
    }

    /// Start routing `session.client_ids` to the media stream `session.id`.
    /// Clients already playing other media are moved to this one.
    pub fn begin_media(&self, session: MediaSession) {
        let routes = session
            .client_ids
            .iter()
            .map(|c| (c.clone(), session.id.clone()))
            .collect();
        self.begin_media_routed(session, routes, Vec::new());
    }

    /// Start a media playback with an explicit client → stream routing.
    ///
    /// `duck_bases` lists ducked (mixed) streams and the music stream each
    /// one is derived from; sessions switch between them without resetting
    /// the client's decoder or buffer.
    pub fn begin_media_routed(
        &self,
        session: MediaSession,
        routes: Vec<(String, String)>,
        duck_bases: Vec<(String, String)>,
    ) {
        let mut superseded: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut media = self.media.write();
            for (stream_id, base) in duck_bases {
                media.duck_bases.insert(stream_id, base);
            }
            for (cid, stream_id) in routes {
                let route = MediaRoute {
                    media_id: session.id.clone(),
                    stream_id,
                };
                if let Some(previous) = media.overrides.insert(cid.clone(), route) {
                    if previous.media_id != session.id {
                        superseded.entry(previous.media_id).or_default().push(cid);
                    }
                }
            }
            for (previous, cids) in &superseded {
                if let Some(prev) = media.sessions.get_mut(previous) {
                    prev.client_ids.retain(|c| !cids.contains(c));
                }
            }
            media.sessions.insert(session.id.clone(), session.clone());
        }
        self.events
            .emit(crate::ws::Event::MediaStarted { media: session });
    }

    /// End a media playback, returning its clients to their group streams.
    pub fn end_media(&self, media_id: &str) -> bool {
        let released = {
            let mut media = self.media.write();
            let existed = media.sessions.remove(media_id).is_some();
            let mut released = Vec::new();
            media.overrides.retain(|cid, route| {
                if route.media_id == media_id {
                    released.push(cid.clone());
                    false
                } else {
                    true
                }
            });
            if !existed && released.is_empty() {
                return false;
            }
            released
        };
        self.events.emit(crate::ws::Event::MediaFinished {
            media_id: media_id.into(),
            client_ids: released,
        });
        true
    }

    /// Forget the ducked streams of a finished playback (after its clients
    /// have switched back).
    pub fn forget_duck_streams(&self, stream_ids: &[String]) {
        let mut media = self.media.write();
        for sid in stream_ids {
            media.duck_bases.remove(sid);
        }
    }

    /// Stop any media playing on these clients (e.g. the user picked a new
    /// source). The media worker ends a playback once no clients remain.
    pub fn release_media_clients(&self, client_ids: &[String]) {
        let mut released: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut media = self.media.write();
            for cid in client_ids {
                if let Some(route) = media.overrides.remove(cid) {
                    released
                        .entry(route.media_id)
                        .or_default()
                        .push(cid.clone());
                }
            }
            for (mid, cids) in &released {
                if let Some(session) = media.sessions.get_mut(mid) {
                    session.client_ids.retain(|c| !cids.contains(c));
                }
            }
        }
        for (media_id, client_ids) in released {
            self.events.emit(crate::ws::Event::MediaFinished {
                media_id,
                client_ids,
            });
        }
    }

    /// Number of clients still routed to a media playback.
    pub fn media_client_count(&self, media_id: &str) -> usize {
        self.media
            .read()
            .overrides
            .values()
            .filter(|route| route.media_id == media_id)
            .count()
    }

    /// Number of clients currently routed to a temporary media stream.
    pub fn media_stream_client_count(&self, stream_id: &str) -> usize {
        self.media
            .read()
            .overrides
            .values()
            .filter(|route| route.stream_id == stream_id)
            .count()
    }

    /// The music stream a ducked media stream is mixed from, if any.
    pub fn duck_stream_base(&self, stream_id: &str) -> Option<String> {
        self.media.read().duck_bases.get(stream_id).cloned()
    }

    /// Media playback currently routed to a client, if any.
    pub fn client_media_id(&self, client_id: &str) -> Option<String> {
        self.media
            .read()
            .overrides
            .get(client_id)
            .map(|route| route.media_id.clone())
    }

    /// All active media playbacks.
    pub fn all_media(&self) -> Vec<MediaSession> {
        self.media.read().sessions.values().cloned().collect()
    }

    // ── Playbacks ─────────────────────────────────────────────────────────

    /// Install the audio server's playback worker channel.
    pub fn set_playback_backend(&self, tx: tokio::sync::mpsc::Sender<PlaybackRequest>) {
        *self.playback_backend.lock() = Some(tx);
    }

    pub fn playback_backend(&self) -> Option<tokio::sync::mpsc::Sender<PlaybackRequest>> {
        self.playback_backend.lock().clone()
    }

    /// Register a playback that has no audio yet. Its speakers keep playing
    /// what they do until [`start_playback`][Self::start_playback].
    pub fn prepare_playback(&self, new: NewPlayback) -> Playback {
        let stream = StreamInfo {
            id: new.id.clone(),
            display_name: Some(new.name.clone()),
            codec: new.codec,
            format: new.format,
            source: new.url.clone(),
            buffer_ms: new.buffer_ms,
            buffer_ms_overridden: false,
            chunk_ms: new.chunk_ms,
            chunk_ms_overridden: false,
            idle_timeout_ms: None,
            silence_on_idle: false,
            status: StreamStatus::Idle,
            recovery: None,
            metadata: None,
            eq_bands: vec![],
            eq_enabled: false,
            temporary: true,
        };
        self.streams.write().insert(new.id.clone(), stream.clone());
        let entry = PlaybackEntry {
            name: new.name,
            url: new.url,
            client_ids: new.client_ids,
            heard_from: None,
        };
        let playback = entry.snapshot(&new.id);
        {
            let mut playbacks = self.playbacks.lock();
            // An older playback that has no audio yet must not take the
            // speakers back when it finally does.
            for other in playbacks.values_mut() {
                if other.heard_from.is_none() {
                    other.client_ids.retain(|c| !entry.client_ids.contains(c));
                }
            }
            playbacks.insert(new.id, entry);
        }
        self.events.emit(crate::ws::Event::StreamAdded { stream });
        playback
    }

    /// Move the speakers of a prepared playback to it. `heard_in` is how long
    /// it takes until they play the first sample. `false` if nobody is left.
    pub fn start_playback(&self, id: &str, heard_in: std::time::Duration) -> bool {
        let mut playbacks = self.playbacks.lock();
        let Some(entry) = playbacks.get_mut(id).filter(|e| !e.client_ids.is_empty()) else {
            return false;
        };
        entry.heard_from = Some(std::time::Instant::now() + heard_in);
        let client_ids = entry.client_ids.clone();
        let playback = entry.snapshot(id);
        self.route_playback_clients(&mut playbacks, &client_ids, Some(id));
        drop(playbacks);
        self.set_stream_status(id, StreamStatus::Playing);
        self.events
            .emit(crate::ws::Event::PlaybackStarted { playback });
        true
    }

    /// Add and remove speakers without interrupting the others. Returns
    /// `false` if the playback does not exist.
    pub fn update_playback_clients(&self, id: &str, add: &[String], remove: &[String]) -> bool {
        let mut playbacks = self.playbacks.lock();
        let Some(entry) = playbacks.get_mut(id) else {
            return false;
        };
        let playing = entry.heard_from.is_some();
        entry.client_ids.retain(|c| !remove.contains(c));
        for client_id in add {
            if !entry.client_ids.contains(client_id) {
                entry.client_ids.push(client_id.clone());
            }
        }
        if playing {
            let leaving = self.clients_on_playback(id, remove);
            self.route_playback_clients(&mut playbacks, &leaving, None);
            self.route_playback_clients(&mut playbacks, add, Some(id));
        }
        true
    }

    /// Stop any playback on these clients, e.g. because the user picked a
    /// source. A playback ends once it has no clients left.
    pub fn release_playback_clients(&self, client_ids: &[String]) {
        let mut playbacks = self.playbacks.lock();
        for entry in playbacks.values_mut() {
            entry.client_ids.retain(|c| !client_ids.contains(c));
        }
        self.route_playback_clients(&mut playbacks, client_ids, None);
    }

    /// End a playback; its clients return to their group's stream.
    pub fn end_playback(&self, id: &str, error: Option<String>) -> bool {
        let mut playbacks = self.playbacks.lock();
        let Some(entry) = playbacks.remove(id) else {
            return false;
        };
        // First, so the clients returning to their group are seen as part of
        // the end and not as leaving on their own.
        self.events.emit(crate::ws::Event::PlaybackFinished {
            playback_id: id.into(),
            error,
        });
        let leaving = self.clients_on_playback(id, &entry.client_ids);
        self.route_playback_clients(&mut playbacks, &leaving, None);
        drop(playbacks);
        self.unregister_stream(id);
        self.events.emit(crate::ws::Event::StreamRemoved {
            stream_id: id.into(),
        });
        true
    }

    /// Number of clients a playback has, or will have once it starts.
    pub fn playback_client_count(&self, id: &str) -> usize {
        self.playbacks
            .lock()
            .get(id)
            .map_or(0, |entry| entry.client_ids.len())
    }

    pub fn all_playbacks(&self) -> Vec<Playback> {
        self.playbacks
            .lock()
            .iter()
            .map(|(id, entry)| entry.snapshot(id))
            .collect()
    }

    fn clients_on_playback(&self, id: &str, client_ids: &[String]) -> Vec<String> {
        let clients = self.clients.read();
        client_ids
            .iter()
            .filter(|c| {
                clients
                    .get(*c)
                    .is_some_and(|c| c.playback_id.as_deref() == Some(id))
            })
            .cloned()
            .collect()
    }

    /// Route clients to a playback or back to their group, and take them out
    /// of the playbacks they leave.
    fn route_playback_clients(
        &self,
        playbacks: &mut HashMap<String, PlaybackEntry>,
        client_ids: &[String],
        playback_id: Option<&str>,
    ) {
        for (id, entry) in playbacks.iter_mut() {
            if playback_id.is_some() && playback_id != Some(id) {
                entry.client_ids.retain(|c| !client_ids.contains(c));
            }
        }
        let mut changed = Vec::new();
        {
            let mut clients = self.clients.write();
            for client_id in client_ids {
                if let Some(client) = clients.get_mut(client_id) {
                    if client.playback_id.as_deref() != playback_id {
                        client.playback_id = playback_id.map(str::to_owned);
                        changed.push(client_id.clone());
                    }
                }
            }
        }
        for client_id in changed {
            self.events.emit(crate::ws::Event::ClientPlaybackChanged {
                client_id,
                playback_id: playback_id.map(str::to_owned),
            });
        }
    }

    /// Register a new stream in the state (idempotent — updates status if already exists).
    #[allow(clippy::too_many_arguments)]
    pub fn register_stream(
        &self,
        id: impl Into<String>,
        display_name: Option<String>,
        codec: impl Into<String>,
        format: impl Into<String>,
        source: impl Into<String>,
        buffer_ms: u32,
        buffer_ms_overridden: bool,
        chunk_ms: u32,
        chunk_ms_overridden: bool,
        idle_timeout_ms: Option<u32>,
        silence_on_idle: bool,
    ) {
        let id = id.into();
        let codec = codec.into();
        let format = format.into();
        let source = source.into();
        // A restarted stream may play something else.
        self.forget_stream_metadata(&id);
        let saved = self.saved_streams.lock().get(&id).cloned();
        let mut streams = self.streams.write();
        streams
            .entry(id.clone())
            .and_modify(|stream| {
                stream.display_name = display_name.clone();
                stream.codec = codec.clone();
                stream.format = format.clone();
                stream.source = source.clone();
                stream.buffer_ms = buffer_ms;
                stream.buffer_ms_overridden = buffer_ms_overridden;
                stream.chunk_ms = chunk_ms;
                stream.chunk_ms_overridden = chunk_ms_overridden;
                stream.idle_timeout_ms = idle_timeout_ms;
                stream.silence_on_idle = silence_on_idle;
            })
            .or_insert_with(|| {
                // Restore EQ settings if this stream was previously saved.
                let (eq_bands, eq_enabled) = saved
                    .map(|s| (s.eq_bands, s.eq_enabled))
                    .unwrap_or_default();

                StreamInfo {
                    id: id.clone(),
                    display_name,
                    codec,
                    format,
                    source,
                    buffer_ms,
                    buffer_ms_overridden,
                    chunk_ms,
                    chunk_ms_overridden,
                    idle_timeout_ms,
                    silence_on_idle,
                    status: StreamStatus::Idle,
                    recovery: None,
                    metadata: None,
                    eq_bands,
                    eq_enabled,
                    temporary: false,
                }
            });
    }

    pub fn unregister_stream(&self, id: &str) {
        self.forget_stream_metadata(id);
        let removed = self.streams.write().remove(id);
        if let Some(stream) = removed {
            self.saved_streams
                .lock()
                .insert(stream.id.clone(), stream_settings(&stream));
        }
    }

    /// Call once every configured stream is registered, `configured` being
    /// their IDs in configuration order.
    ///
    /// Without a stream called `default`, drop its placeholder and start an
    /// untouched default group on the first stream that does exist.
    pub fn finish_stream_registration(&self, configured: &[String]) {
        let Some(first) = configured.first() else {
            return;
        };
        if configured.iter().any(|id| id == "default") {
            return;
        }
        self.unregister_stream("default");
        if let Some(group) = self.groups.write().get_mut("default") {
            if group.stream_id == "default" {
                group.stream_id = first.clone();
            }
        }
    }

    pub fn stream_status(&self, id: &str) -> Option<StreamStatus> {
        self.streams.read().get(id).map(|s| s.status.clone())
    }

    pub fn all_streams(&self) -> Vec<StreamInfo> {
        self.streams.read().values().cloned().collect()
    }

    pub fn uptime_secs(&self) -> i64 {
        (Utc::now() - self.start_time).num_seconds()
    }

    pub fn events(&self) -> Arc<EventBus> {
        self.events.clone()
    }

    // ── Transport ─────────────────────────────────────────────────────────

    /// Initialise transport config from the loaded config file.
    /// Must be called once from `main` before accepting connections.
    pub fn set_transport_config(&self, mode: TransportMode, server_udp_port: u16) {
        let mut t = self.transport.lock();
        t.mode = mode;
        t.server_udp_port = server_udp_port;
    }

    /// Current active transport mode.
    pub fn transport_mode(&self) -> TransportMode {
        self.transport.lock().mode
    }

    /// Server UDP port for RTP media delivery (`0` = not configured).
    pub fn server_udp_port(&self) -> u16 {
        self.transport.lock().server_udp_port
    }

    /// Change the active transport mode and broadcast a `TransportModeChanged` event.
    pub fn set_transport_mode(&self, mode: TransportMode) {
        let udp_port = {
            let mut t = self.transport.lock();
            t.mode = mode;
            t.server_udp_port
        };
        self.events.emit(crate::ws::Event::TransportModeChanged {
            mode: mode.to_string(),
            server_udp_port: udp_port,
        });
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_zone_keeps_its_name_and_source_over_a_restart() {
        let state = ServerState::new(Arc::new(EventBus::new()), None, vec![], vec![]);
        state.restore_groups(vec![PersistedGroup {
            id: "default".into(),
            name: "Living room".into(),
            stream_id: "radio".into(),
        }]);
        let groups = state.all_groups();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "Living room");
        assert_eq!(groups[0].stream_id, "radio");
    }

    fn song(title: &str) -> Option<StreamMetadata> {
        Some(StreamMetadata {
            title: Some(title.into()),
            artist: None,
            album: None,
            artwork_url: None,
            duration_ms: None,
            position_ms: None,
            position_updated_at: None,
        })
    }

    #[test]
    fn metadata_does_not_survive_a_stream_restart() {
        let state = ServerState::new(Arc::new(EventBus::new()), None, vec![], vec![]);
        let register = |id: &str| {
            state.register_stream(id, None, "pcm", "", "-", 200, false, 10, false, None, false)
        };
        let title = |id: &str| {
            let streams = state.all_streams();
            let stream = streams.into_iter().find(|s| s.id == id).unwrap();
            stream.metadata.and_then(|m| m.title)
        };
        register("radio");
        register("meta");
        state.follow_stream_metadata("meta", "radio");
        assert!(state.set_stream_metadata("radio", song("Old song")));
        assert_eq!(title("meta").as_deref(), Some("Old song"));

        register("radio");
        assert_eq!((title("radio"), title("meta")), (None, None));
    }
    use std::sync::{Arc, Mutex};

    fn state() -> Arc<ServerState> {
        Arc::new(ServerState::new(
            Arc::new(EventBus::new()),
            None,
            vec![],
            vec![],
        ))
    }

    fn state_with_known_client_limit(max_known_clients: usize) -> Arc<ServerState> {
        Arc::new(ServerState::new_with_known_client_limit(
            Arc::new(EventBus::new()),
            None,
            vec![],
            vec![],
            max_known_clients,
        ))
    }

    fn addr() -> SocketAddr {
        "127.0.0.1:50000".parse().unwrap()
    }

    fn connect(s: &ServerState, id: &str) {
        s.client_connected(id, "pi", "Sonium", "linux", "aarch64", addr(), 2);
    }

    fn media(id: &str, clients: &[&str], volume: Option<u8>) -> MediaSession {
        MediaSession {
            id: id.into(),
            url: "http://example.com/a.mp3".into(),
            client_ids: clients.iter().map(|c| c.to_string()).collect(),
            volume,
            mode: Default::default(),
            started_at: Utc::now(),
        }
    }

    #[test]
    fn media_overrides_stream_and_volume_until_it_ends() {
        let s = state();
        connect(&s, "a");
        connect(&s, "b");
        s.set_volume("a", 70, true);
        s.begin_media(media("m1", &["a"], Some(35)));

        assert_eq!(s.client_stream_id("a").as_deref(), Some("m1"));
        assert_eq!(s.client_stream_id("b").as_deref(), Some("default"));
        assert_eq!(s.client_group_stream_id("a").as_deref(), Some("default"));
        assert_eq!(s.effective_volume("a"), Some((35, false)));
        // The stored (persisted) volume is untouched.
        assert_eq!(s.get_volume("a"), Some((70, true)));
        assert_eq!(s.media_client_count("m1"), 1);

        assert!(s.end_media("m1"));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        assert_eq!(s.effective_volume("a"), Some((70, true)));
        assert!(s.all_media().is_empty());
        assert!(!s.end_media("m1"));
    }

    #[test]
    fn newer_media_supersedes_older_for_shared_clients() {
        let s = state();
        connect(&s, "a");
        connect(&s, "b");
        s.begin_media(media("m1", &["a", "b"], None));
        s.begin_media(media("m2", &["b"], None));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("m1"));
        assert_eq!(s.client_stream_id("b").as_deref(), Some("m2"));
        assert_eq!(s.media_client_count("m1"), 1);
        // Ending the older media must not release the newer one's client.
        s.end_media("m1");
        assert_eq!(s.client_stream_id("b").as_deref(), Some("m2"));
    }

    #[test]
    fn selecting_a_group_source_interrupts_media() {
        let s = state();
        connect(&s, "a");
        s.begin_media(media("m1", &["a"], None));
        assert!(s.set_group_stream("default", "default"));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        assert_eq!(s.media_client_count("m1"), 0);
    }

    fn prepare(s: &ServerState, id: &str, clients: &[&str]) {
        s.prepare_playback(NewPlayback {
            id: id.into(),
            name: "Music Assistant".into(),
            url: "http://ma.local/flow.flac".into(),
            client_ids: clients.iter().map(|c| c.to_string()).collect(),
            codec: "opus".into(),
            format: "48000:16:2".into(),
            buffer_ms: 1000,
            chunk_ms: 20,
        });
    }

    fn play(s: &ServerState, id: &str, clients: &[&str]) {
        prepare(s, id, clients);
        assert!(s.start_playback(id, std::time::Duration::ZERO));
    }

    #[test]
    fn a_playback_replaces_the_zone_source_until_it_ends() {
        let s = state();
        connect(&s, "a");
        connect(&s, "b");
        prepare(&s, "play-1", &["a"]);
        // Nothing changes for the listeners until there is audio.
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));

        s.start_playback("play-1", std::time::Duration::ZERO);
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-1"));
        assert_eq!(s.client_stream_id("b").as_deref(), Some("default"));
        assert_eq!(s.client_group_stream_id("a").as_deref(), Some("default"));

        assert!(s.end_playback("play-1", None));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        assert!(s.all_playbacks().is_empty());
        assert!(!s.all_streams().iter().any(|stream| stream.id == "play-1"));
        assert!(!s.end_playback("play-1", None));
    }

    #[test]
    fn an_announcement_returns_to_the_playback_it_interrupted() {
        let s = state();
        connect(&s, "a");
        play(&s, "play-1", &["a"]);
        s.begin_media(media("doorbell", &["a"], Some(60)));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("doorbell"));
        assert_eq!(s.client_music_stream_id("a").as_deref(), Some("play-1"));

        s.end_media("doorbell");
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-1"));
        assert_eq!(s.playback_client_count("play-1"), 1);
    }

    #[test]
    fn speakers_join_and_leave_a_running_playback() {
        let s = state();
        for id in ["a", "b", "c"] {
            connect(&s, id);
        }
        play(&s, "play-1", &["a", "b"]);
        let ids = |ids: &[&str]| ids.iter().map(|c| c.to_string()).collect::<Vec<_>>();

        assert!(s.update_playback_clients("play-1", &ids(&["c"]), &ids(&["a"])));
        assert_eq!(s.all_playbacks()[0].client_ids, ids(&["b", "c"]));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        assert_eq!(s.client_stream_id("c").as_deref(), Some("play-1"));
        assert!(!s.update_playback_clients("nope", &ids(&["a"]), &[]));
    }

    #[test]
    fn a_newer_playback_takes_over_even_if_the_older_one_is_slower_to_start() {
        let s = state();
        connect(&s, "a");
        prepare(&s, "slow", &["a"]);
        prepare(&s, "newer", &["a"]);
        assert!(s.start_playback("newer", std::time::Duration::ZERO));
        assert_eq!(s.playback_client_count("slow"), 0);
        s.start_playback("slow", std::time::Duration::ZERO);
        assert_eq!(s.client_stream_id("a").as_deref(), Some("newer"));
    }

    #[test]
    fn a_running_playback_keeps_its_speakers_until_the_next_one_has_audio() {
        let s = state();
        connect(&s, "a");
        play(&s, "play-1", &["a"]);
        prepare(&s, "play-2", &["a"]);
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-1"));
        s.start_playback("play-2", std::time::Duration::ZERO);
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-2"));
        assert_eq!(s.playback_client_count("play-1"), 0);
        // The old one ends afterwards and must not take the speaker along.
        s.end_playback("play-1", None);
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-2"));
    }

    /// So that applications can tell an end from a speaker that left.
    #[test]
    fn the_end_of_a_playback_is_announced_before_its_speakers_return() {
        let s = state();
        connect(&s, "a");
        play(&s, "play-1", &["a"]);
        let mut events = s.events().subscribe();
        s.end_playback("play-1", None);
        let mut order = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                crate::ws::Event::PlaybackFinished { .. } => order.push("finished"),
                crate::ws::Event::ClientPlaybackChanged { .. } => order.push("returned"),
                crate::ws::Event::StreamRemoved { .. } => order.push("removed"),
                _ => {}
            }
        }
        assert_eq!(order, ["finished", "returned", "removed"]);
    }

    #[test]
    fn selecting_a_group_source_or_deleting_the_speaker_ends_its_playback() {
        let s = state();
        connect(&s, "a");
        connect(&s, "b");
        play(&s, "play-1", &["a", "b"]);
        s.client_disconnected("b");
        assert!(s.delete_client("b"));
        assert_eq!(s.playback_client_count("play-1"), 1);

        assert!(s.set_group_stream("default", "default"));
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        assert_eq!(s.playback_client_count("play-1"), 0);
    }

    #[test]
    fn a_speaker_that_reconnects_rejoins_the_playback() {
        let s = state();
        connect(&s, "a");
        play(&s, "play-1", &["a"]);
        s.client_disconnected("a");
        connect(&s, "a");
        assert_eq!(s.client_stream_id("a").as_deref(), Some("play-1"));
    }

    #[test]
    fn a_playback_stream_cannot_be_picked_as_a_zone_source_nor_is_it_saved() {
        let dir = tempfile::tempdir().unwrap();
        let persistence = Arc::new(PersistenceStore::new(dir.path()));
        let s = ServerState::new(
            Arc::new(EventBus::new()),
            Some(persistence.clone()),
            vec![],
            vec![],
        );
        connect(&s, "a");
        play(&s, "play-1", &["a"]);
        assert!(!s.set_group_stream("default", "play-1"));
        s.set_volume("a", 40, false);
        assert!(!persistence
            .load()
            .streams
            .iter()
            .any(|st| st.id == "play-1"));
    }

    #[test]
    fn elapsed_time_counts_what_listeners_have_heard() {
        let s = state();
        connect(&s, "a");
        prepare(&s, "play-1", &["a"]);
        assert_eq!(s.all_playbacks()[0].elapsed_ms, None);
        s.start_playback("play-1", std::time::Duration::from_secs(60));
        // The first sample is still on its way through the buffers.
        let elapsed = s.all_playbacks()[0].elapsed_ms.unwrap();
        assert!((-60_000..-59_000).contains(&elapsed), "{elapsed}");
    }

    #[test]
    fn evicts_the_least_recently_seen_disconnected_client_at_known_client_capacity() {
        let s = state_with_known_client_limit(2);
        connect(&s, "active-client");
        connect(&s, "old-client");
        s.client_disconnected("old-client");

        s.try_client_connected(
            "new-client",
            "new-pi",
            "Sonium",
            "linux",
            "aarch64",
            addr(),
            2,
        )
        .expect("a disconnected LRU client can be replaced");

        assert!(s.get_client("old-client").is_none());
        assert!(s.get_client("active-client").unwrap().is_connected());
        assert!(s.get_client("new-client").unwrap().is_connected());
        assert!(!s
            .get_group("default")
            .unwrap()
            .client_ids
            .contains(&"old-client".to_string()));
    }

    #[test]
    fn rejects_a_duplicate_active_id_without_replacing_its_session_state() {
        let s = state();
        s.try_client_connected(
            "living-room-1",
            "first-host",
            "Sonium",
            "linux",
            "aarch64",
            addr(),
            2,
        )
        .expect("first session admitted");

        assert!(s
            .try_client_connected(
                "living-room-1",
                "second-host",
                "Sonium",
                "linux",
                "aarch64",
                addr(),
                2,
            )
            .is_err());
        assert_eq!(
            s.get_client("living-room-1").unwrap().hostname,
            "first-host"
        );
    }

    #[test]
    fn stale_disconnect_generation_cannot_mark_a_reconnected_client_offline() {
        let s = state();
        let first = s
            .try_client_connected(
                "generation-client",
                "first-host",
                "Sonium",
                "linux",
                "aarch64",
                addr(),
                2,
            )
            .expect("first session admitted");
        assert!(s.client_disconnected_generation("generation-client", first));

        let second = s
            .try_client_connected(
                "generation-client",
                "second-host",
                "Sonium",
                "linux",
                "aarch64",
                addr(),
                2,
            )
            .expect("reconnect admitted after the first session exits");

        assert_ne!(first, second);
        assert!(!s.client_disconnected_generation("generation-client", first));
        assert!(s.get_client("generation-client").unwrap().is_connected());
    }

    #[test]
    fn delete_and_reconnect_keep_the_replacement_membership_and_event_order() {
        use std::sync::mpsc;
        use std::time::Duration;

        let s = state();
        connect(&s, "generation-client");
        s.client_disconnected("generation-client");
        let mut events = s.events().subscribe();
        let lifecycle = s.client_lifecycle.lock();

        let (delete_done_tx, delete_done_rx) = mpsc::channel();
        let deleting = s.clone();
        std::thread::spawn(move || {
            delete_done_tx
                .send(deleting.delete_client("generation-client"))
                .unwrap();
        });

        let (reconnect_done_tx, reconnect_done_rx) = mpsc::channel();
        let reconnecting = s.clone();
        std::thread::spawn(move || {
            reconnect_done_tx
                .send(reconnecting.try_client_connected(
                    "generation-client",
                    "replacement-host",
                    "Sonium",
                    "linux",
                    "aarch64",
                    addr(),
                    2,
                ))
                .unwrap();
        });

        drop(lifecycle);
        let deleted = delete_done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let reconnected = reconnect_done_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .expect("replacement session is admitted");

        // Both operations may acquire the lifecycle mutex first. If reconnect
        // wins, delete observes the replacement and is rejected; if delete
        // wins, it emits ClientDeleted while still holding the mutex, followed
        // by reconnect's ClientConnected event. In either case, the mutex
        // guarantees that the operations cannot interleave.
        let first = events.try_recv().unwrap();
        if matches!(
            first,
            crate::ws::Event::ClientDeleted { ref client_id }
                if client_id == "generation-client"
        ) {
            assert!(deleted);
            assert!(matches!(
                events.try_recv().unwrap(),
                crate::ws::Event::ClientConnected { ref client }
                    if client.hostname == "replacement-host"
            ));
        } else {
            assert!(!deleted);
            assert!(matches!(
                first,
                crate::ws::Event::ClientConnected { ref client }
                    if client.hostname == "replacement-host"
            ));
            assert!(events.try_recv().is_err());
        }

        let replacement = s.get_client("generation-client").unwrap();
        assert_eq!(replacement.hostname, "replacement-host");
        assert!(replacement.is_connected());
        assert!(s
            .get_group("default")
            .unwrap()
            .client_ids
            .contains(&"generation-client".to_string()));

        assert_eq!(reconnected, replacement.session_generation);
    }

    #[test]
    fn removal_hook_runs_on_disconnect_delete_and_lru_eviction() {
        let s = state_with_known_client_limit(1);
        let removed = Arc::new(Mutex::new(Vec::<String>::new()));
        let observed = removed.clone();
        s.set_client_removal_hook(Arc::new(move |id, _generation| {
            observed.lock().unwrap().push(id.to_owned())
        }));

        connect(&s, "first-client");
        s.client_disconnected("first-client");
        assert!(s.delete_client("first-client"));

        connect(&s, "evicted-client");
        s.client_disconnected("evicted-client");
        s.try_client_connected(
            "replacement-client",
            "pi",
            "Sonium",
            "linux",
            "aarch64",
            addr(),
            2,
        )
        .expect("disconnected client can be evicted");

        assert_eq!(
            *removed.lock().unwrap(),
            vec![
                "first-client",
                "first-client",
                "evicted-client",
                "evicted-client"
            ]
        );
    }

    #[test]
    fn unsafe_persisted_client_ids_are_not_restored() {
        let saved_clients = vec![PersistedClient {
            id: "living room/speaker".into(),
            hostname: "pi".into(),
            display_name: None,
            volume: 100,
            muted: false,
            latency_ms: 0,
            observability_enabled: false,
            dsp: None,
            group_id: "default".into(),
            last_seen: Utc::now(),
        }];
        let s = ServerState::new(Arc::new(EventBus::new()), None, saved_clients, vec![]);

        assert!(
            s.get_client("living room/speaker").is_none(),
            "an unadmitted ID must not occupy persistent server state"
        );
    }

    #[test]
    fn unsafe_connected_client_ids_are_not_added_or_persisted() {
        let s = state();

        s.client_connected(
            "living room/speaker",
            "pi",
            "Sonium",
            "linux",
            "aarch64",
            addr(),
            2,
        );

        assert!(s.all_clients().is_empty());
    }

    #[test]
    fn client_connect_appears_in_list() {
        let s = state();
        connect(&s, "pi-1");
        let clients = s.all_clients();
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].id, "pi-1");
        assert!(clients[0].is_connected());
    }

    #[test]
    fn client_added_to_default_group() {
        let s = state();
        connect(&s, "pi-1");
        let grp = s.get_group("default").unwrap();
        assert!(grp.client_ids.contains(&"pi-1".to_string()));
    }

    #[test]
    fn client_disconnect_changes_status() {
        let s = state();
        connect(&s, "pi-1");
        s.client_disconnected("pi-1");
        assert!(!s.get_client("pi-1").unwrap().is_connected());
    }

    #[test]
    fn set_volume_updates_client() {
        let s = state();
        connect(&s, "pi-1");
        s.set_volume("pi-1", 50, true);
        let c = s.get_client("pi-1").unwrap();
        assert_eq!(c.volume, 50);
        assert!(c.muted);
    }

    #[test]
    fn set_volume_unknown_client_returns_none() {
        let s = state();
        assert!(s.set_volume("ghost", 50, false).is_none());
    }

    #[test]
    fn create_and_delete_group() {
        let s = state();
        let id = s.create_group("Kitchen", "default");
        assert!(s.get_group(&id).is_some());
        assert!(s.delete_group(&id));
        assert!(s.get_group(&id).is_none());
    }

    #[test]
    fn cannot_delete_default_group() {
        let s = state();
        assert!(!s.delete_group("default"));
    }

    #[test]
    fn move_client_between_groups() {
        let s = state();
        let gid = s.create_group("Bedroom", "default");
        connect(&s, "pi-1");
        assert!(s.set_client_group("pi-1", &gid));
        assert_eq!(s.get_client("pi-1").unwrap().group_id, gid);
        // removed from default
        assert!(!s
            .get_group("default")
            .unwrap()
            .client_ids
            .contains(&"pi-1".to_string()));
    }

    #[test]
    fn set_group_stream_unknown_stream_fails() {
        let s = state();
        assert!(!s.set_group_stream("default", "nonexistent"));
    }

    #[test]
    fn rename_group_works() {
        let s = state();
        assert!(s.rename_group("default", "Living Room"));
        assert_eq!(s.get_group("default").unwrap().name, "Living Room");
    }

    #[test]
    fn rename_group_unknown_returns_false() {
        let s = state();
        assert!(!s.rename_group("ghost", "Anything"));
    }

    #[test]
    fn delete_disconnected_client() {
        let s = state();
        connect(&s, "pi-1");
        s.client_disconnected("pi-1");
        assert!(s.delete_client("pi-1"));
        assert!(s.get_client("pi-1").is_none());
        assert!(!s
            .get_group("default")
            .unwrap()
            .client_ids
            .contains(&"pi-1".to_string()));
    }

    #[test]
    fn delete_client_with_persistence_releases_the_client_lock_before_saving() {
        use std::sync::mpsc;
        use std::time::Duration;
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let persistence = Arc::new(PersistenceStore::new(dir.path()));
        let s = Arc::new(ServerState::new(
            Arc::new(EventBus::new()),
            Some(persistence.clone()),
            vec![],
            vec![],
        ));
        connect(&s, "pi-1");
        s.client_disconnected("pi-1");

        let (done_tx, done_rx) = mpsc::channel();
        let deleting = s.clone();
        std::thread::spawn(move || done_tx.send(deleting.delete_client("pi-1")).unwrap());

        assert!(
            done_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "deletion must finish instead of recursively locking clients during persistence"
        );
        let clients = persistence.load().clients;
        assert!(
            clients.is_empty(),
            "deleted client must not remain persisted"
        );
    }

    #[test]
    fn cannot_delete_connected_client() {
        let s = state();
        connect(&s, "pi-1");
        assert!(!s.delete_client("pi-1"));
    }

    #[test]
    fn set_client_name() {
        let s = state();
        connect(&s, "pi-1");
        assert!(s.set_client_name("pi-1", Some("Living Room Speaker".into())));
        assert_eq!(
            s.get_client("pi-1").unwrap().display_name.as_deref(),
            Some("Living Room Speaker")
        );
    }

    #[test]
    fn speaker_processing_survives_a_restart_and_reports_do_not() {
        use sonium_protocol::messages::{DspReport, DspSettings};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PersistenceStore::new(dir.path()));
        let new = |clients| {
            ServerState::new(
                Arc::new(EventBus::new()),
                Some(store.clone()),
                clients,
                vec![],
            )
        };
        let s = new(vec![]);
        connect(&s, "pi-1");
        s.set_client_dsp_version("pi-1", 1);
        let mut settings = DspSettings::default();
        settings.speaker.channels[0].delay_ms = 3.0;
        let revision = s
            .set_client_dsp("pi-1", true, settings.clone())
            .unwrap()
            .revision;
        let mut report = DspReport {
            revision: revision + 1,
            active: true,
            latency_us: 5_146,
            sample_rate: 48_000,
            error: None,
        };
        assert!(!s.report_client_dsp("pi-1", &report), "other settings");
        assert_eq!(s.get_client("pi-1").unwrap().dsp.latency_us(), 0);
        report.revision = revision;
        assert!(s.report_client_dsp("pi-1", &report));
        assert_eq!(s.get_client("pi-1").unwrap().dsp.latency_us(), 5_146);

        let generation = s.get_client("pi-1").unwrap().session_generation;
        s.client_disconnected_generation("pi-1", generation);
        assert_eq!(s.get_client("pi-1").unwrap().dsp.report, None);

        s.save_dsp_preset("Patio", settings.clone()).unwrap();

        let saved = store.load();
        let restarted = new(saved.clients);
        restarted.restore_dsp_presets(saved.dsp_presets);
        let presets = restarted.dsp_presets();
        assert_eq!(presets.last().unwrap().name, "Patio");
        assert!(!presets.last().unwrap().builtin);
        let dsp = restarted.get_client("pi-1").unwrap().dsp;
        assert!(dsp.enabled && !dsp.supported && dsp.report.is_none());
        assert_eq!(*dsp.settings, settings);
    }

    #[test]
    fn client_restored_from_persisted_state() {
        let saved_clients = vec![PersistedClient {
            id: "pi-1".into(),
            hostname: "pi".into(),
            display_name: Some("Kitchen".into()),
            volume: 60,
            muted: true,
            latency_ms: 50,
            observability_enabled: false,
            dsp: None,
            group_id: "default".into(),
            last_seen: Utc::now(),
        }];
        let s = Arc::new(ServerState::new(
            Arc::new(EventBus::new()),
            None,
            saved_clients,
            vec![],
        ));
        s.client_connected("pi-1", "pi", "Sonium", "linux", "aarch64", addr(), 2);
        let c = s.get_client("pi-1").unwrap();
        assert_eq!(c.volume, 60);
        assert!(c.muted);
        assert_eq!(c.latency_ms, 50);
        assert_eq!(c.display_name.as_deref(), Some("Kitchen"));
    }

    #[test]
    fn deleted_or_evicted_client_does_not_restore_the_startup_snapshot() {
        let saved_client = PersistedClient {
            id: "pi-1".into(),
            hostname: "pi".into(),
            display_name: Some("Stale Name".into()),
            volume: 23,
            muted: true,
            latency_ms: 50,
            observability_enabled: true,
            dsp: None,
            group_id: "default".into(),
            last_seen: Utc::now(),
        };

        let deleted = ServerState::new(
            Arc::new(EventBus::new()),
            None,
            vec![saved_client.clone()],
            vec![],
        );
        assert!(deleted.delete_client("pi-1"));
        connect(&deleted, "pi-1");
        let client = deleted.get_client("pi-1").unwrap();
        assert_eq!(client.volume, 100);
        assert!(!client.muted);
        assert_eq!(client.display_name, None);

        let evicted = ServerState::new_with_known_client_limit(
            Arc::new(EventBus::new()),
            None,
            vec![saved_client],
            vec![],
            1,
        );
        connect(&evicted, "replacement");
        evicted.client_disconnected("replacement");
        connect(&evicted, "pi-1");
        let client = evicted.get_client("pi-1").unwrap();
        assert_eq!(client.volume, 100);
        assert!(!client.muted);
        assert_eq!(client.display_name, None);
    }

    #[test]
    fn recovery_event_matches_rest_state_and_includes_retry_context() {
        let s = state();
        let mut events = s.events().subscribe();

        s.set_stream_recovering("default", 3, 200);

        let stream = s
            .all_streams()
            .into_iter()
            .find(|stream| stream.id == "default")
            .unwrap();
        assert_eq!(stream.status, StreamStatus::Recovering);
        assert_eq!(
            stream.recovery,
            Some(StreamRecovery {
                attempt: 3,
                retry_in_ms: 200,
            })
        );
        match events.try_recv().unwrap() {
            crate::ws::Event::StreamStatus {
                stream_id,
                status,
                recovery,
            } => {
                assert_eq!(stream_id, "default");
                assert_eq!(status, StreamStatus::Recovering);
                assert_eq!(recovery, stream.recovery);
            }
            event => panic!("unexpected event: {event:?}"),
        }
    }

    #[test]
    fn stream_status_hook_receives_recovery_context_for_metrics() {
        let s = state();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let hook_observed = observed.clone();
        s.set_stream_status_hook(Arc::new(move |id, status, recovery| {
            hook_observed
                .lock()
                .unwrap()
                .push((id.to_owned(), status, recovery));
        }));

        s.set_stream_recovering("default", 2, 100);

        assert_eq!(
            *observed.lock().unwrap(),
            vec![(
                "default".to_owned(),
                StreamStatus::Recovering,
                Some(StreamRecovery {
                    attempt: 2,
                    retry_in_ms: 100,
                }),
            )]
        );
    }

    fn saved_group(id: &str, name: &str, stream: &str) -> PersistedGroup {
        PersistedGroup {
            id: id.into(),
            name: name.into(),
            stream_id: stream.into(),
        }
    }

    fn saved_client(id: &str, group: &str) -> PersistedClient {
        PersistedClient {
            id: id.into(),
            hostname: id.into(),
            display_name: None,
            volume: 50,
            muted: false,
            latency_ms: 0,
            observability_enabled: false,
            dsp: None,
            group_id: group.into(),
            last_seen: "2020-01-01T00:00:00Z".parse().unwrap(),
        }
    }

    fn register(s: &ServerState, id: &str) {
        s.register_stream(id, None, "pcm", "", "-", 200, false, 10, false, None, false);
    }

    fn stream_ids(s: &ServerState) -> Vec<String> {
        s.all_streams().into_iter().map(|s| s.id).collect()
    }

    #[test]
    fn deleting_a_group_announces_where_its_members_went() {
        let s = state();
        let group = s.create_group("Kitchen", "default");
        connect(&s, "a");
        s.set_client_group("a", &group);
        let mut events = s.events().subscribe();

        assert!(s.delete_group(&group));

        assert_eq!(s.get_client("a").unwrap().group_id, "default");
        assert_eq!(s.get_group("default").unwrap().client_ids, ["a"]);
        let moved = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(event, crate::ws::Event::ClientGroupChanged { client_id, group_id }
                if client_id == "a" && group_id == "default")
        });
        assert!(moved, "sessions only change stream on ClientGroupChanged");
    }

    #[test]
    fn group_changes_do_not_deadlock_with_group_deletion() {
        let s = state();
        connect(&s, "a");
        let (done, finished) = std::sync::mpsc::channel();
        for mover in [true, false] {
            let (s, done) = (s.clone(), done.clone());
            std::thread::spawn(move || {
                for _ in 0..3_000 {
                    let group = s.create_group("g", "default");
                    if mover {
                        s.set_client_group("a", &group);
                    }
                    s.delete_group(&group);
                }
                let _ = done.send(());
            });
        }
        for _ in 0..2 {
            finished
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("group operations deadlocked");
        }
    }

    #[test]
    fn clients_of_a_missing_group_return_to_the_default_group() {
        let s = ServerState::new(
            Arc::new(EventBus::new()),
            None,
            vec![saved_client("a", "gone")],
            vec![],
        );
        s.restore_groups(vec![]);
        assert_eq!(s.get_client("a").unwrap().group_id, "default");
        assert_eq!(s.client_stream_id("a").as_deref(), Some("default"));
        connect(&s, "a");
        assert_eq!(s.get_group("default").unwrap().client_ids, ["a"]);
    }

    #[test]
    fn default_group_keeps_its_name_and_stream_across_restarts() {
        let s = state();
        s.restore_groups(vec![saved_group("default", "House", "radio")]);
        let group = s.get_group("default").unwrap();
        assert_eq!(
            (group.name.as_str(), group.stream_id.as_str()),
            ("House", "radio")
        );
    }

    #[test]
    fn unconfigured_streams_are_hidden_but_keep_their_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PersistenceStore::new(dir.path()));
        let saved = PersistedStream {
            id: "attic".into(),
            eq_bands: vec![],
            eq_enabled: true,
        };
        let s = ServerState::new(
            Arc::new(EventBus::new()),
            Some(store.clone()),
            vec![],
            vec![saved],
        );
        register(&s, "radio");
        s.finish_stream_registration(&["radio".into()]);

        assert_eq!(stream_ids(&s), ["radio"]);
        assert_eq!(s.get_group("default").unwrap().stream_id, "radio");
        connect(&s, "a");
        let streams = store.load().streams;
        assert!(streams.iter().any(|s| s.id == "attic" && s.eq_enabled));
    }

    #[test]
    fn saving_keeps_when_an_absent_client_was_last_seen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PersistenceStore::new(dir.path()));
        let absent = saved_client("old", "default");
        let last_seen = absent.last_seen;
        let s = ServerState::new(
            Arc::new(EventBus::new()),
            Some(store.clone()),
            vec![absent],
            vec![],
        );
        connect(&s, "new");
        let clients = store.load().clients;
        let old = clients.iter().find(|c| c.id == "old").unwrap();
        assert_eq!(old.last_seen, last_seen);
    }
}
