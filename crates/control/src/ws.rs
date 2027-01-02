//! WebSocket event broadcaster.
//!
//! [`EventBus`] distributes [`Event`]s to all connected browser sessions.
//! The server emits events from the [`crate::state::ServerState`] mutation
//! methods; connected WebSocket handlers subscribe and forward them as JSON.

use crate::announcements::AnnouncementLifecycle;
use crate::state::{ClientInfo, Group, StreamRecovery, StreamStatus};
use serde::Serialize;
use sonium_protocol::messages::{EqBand, HealthReport};
use tokio::sync::broadcast;

/// All events that can be pushed to connected web UI clients.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Event {
    ClientConnected {
        client: ClientInfo,
    },
    ClientDisconnected {
        client_id: String,
    },
    ClientDeleted {
        client_id: String,
    },
    ClientRenamed {
        client_id: String,
        display_name: String,
    },
    VolumeChanged {
        client_id: String,
        volume: u8,
        muted: bool,
    },
    LatencyChanged {
        client_id: String,
        latency_ms: i32,
    },
    /// The speaker processing of a client was changed, or it reported another latency.
    ClientDspChanged {
        client_id: String,
        dsp: crate::dsp::ClientDsp,
    },
    ClientObservabilityChanged {
        client_id: String,
        enabled: bool,
    },
    ClientGroupChanged {
        client_id: String,
        group_id: String,
    },
    GroupCreated {
        group: Group,
    },
    GroupDeleted {
        group_id: String,
    },
    GroupRenamed {
        group_id: String,
        name: String,
    },
    GroupStreamChanged {
        group_id: String,
        stream_id: String,
    },
    StreamStatus {
        stream_id: String,
        status: StreamStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        recovery: Option<StreamRecovery>,
    },
    /// The stream plays something else; `null` when that is no longer known.
    StreamMetadata {
        stream_id: String,
        metadata: Option<crate::metadata::StreamMetadata>,
    },
    StreamRestarted {
        stream_id: String,
    },
    StreamRemoved {
        stream_id: String,
    },
    /// Emitted periodically so the UI can show server uptime / clock.
    Heartbeat {
        uptime_s: i64,
    },
    /// Emitted ~10 times/s so the UI can show a per-stream VU meter.
    StreamLevel {
        stream_id: String,
        rms_db: f32,
    },
    /// Emitted when the operator changes a client's EQ bands.
    StreamEqChanged {
        stream_id: String,
        eq_bands: Vec<EqBand>,
        enabled: bool,
    },
    ClientHealth {
        client_id: String,
        health: HealthReport,
    },
    /// One-shot media (announcement / TTS / `play_media`) started on clients.
    MediaStarted {
        media: crate::media::MediaSession,
    },
    /// One-shot media finished or was stopped for these clients; they return
    /// to their group's stream.
    MediaFinished {
        media_id: String,
        client_ids: Vec<String>,
    },
    /// A temporary stream appeared; it carries the playback with the same ID.
    StreamAdded {
        stream: crate::state::StreamInfo,
    },
    /// Another application started to play on these speakers.
    PlaybackStarted {
        playback: crate::playback::Playback,
    },
    /// A playback ended, was stopped or (with `error`) never had any audio.
    PlaybackFinished {
        playback_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The client joined a playback, or returned to its group's stream (`null`).
    ClientPlaybackChanged {
        client_id: String,
        playback_id: Option<String>,
    },
    /// Emitted when the operator changes the active media transport mode.
    TransportModeChanged {
        mode: String,
        server_udp_port: u16,
    },
    /// Bounded announcement lifecycle transition for the control-plane UI.
    AnnouncementLifecycle {
        announcement_id: String,
        group_id: String,
        lifecycle: AnnouncementLifecycle,
        resume: bool,
    },
}

/// Broadcast channel wrapper for [`Event`]s.
///
/// Clone cheaply — all clones share the same underlying channel.
pub struct EventBus {
    sender: broadcast::Sender<Event>,
}

impl EventBus {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(256);
        Self { sender }
    }

    /// Emit an event to all active subscribers.
    pub fn emit(&self, event: Event) {
        // Ignore if no subscribers (normal at startup)
        let _ = self.sender.send(event);
    }

    /// Subscribe to receive future events.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.sender.subscribe()
    }

    pub fn receiver_count(&self) -> usize {
        self.sender.receiver_count()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}
