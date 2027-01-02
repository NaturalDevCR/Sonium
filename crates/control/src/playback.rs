//! Playbacks: music another application plays on a set of speakers.
//!
//! A playback sits between a zone's own source and announcements. While it
//! runs, its speakers leave the stream of their group; announcements still play
//! on top of it and return to it. The audio travels on a temporary stream with
//! the ID of the playback, so metadata, levels and ducking work as on any other
//! stream. Playbacks are runtime-only and never persisted.

use serde::{Deserialize, Serialize};
use std::time::Instant;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    /// Waiting for the first audio; the speakers still play what they did.
    Starting,
    Playing,
}

/// A playback as shown by the control API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playback {
    /// Unique ID; also the ID of the temporary stream carrying the audio.
    pub id: String,
    /// Application that started it.
    pub name: String,
    pub url: String,
    pub client_ids: Vec<String>,
    pub status: PlaybackStatus,
    /// How much of it listeners have heard so far. Negative while the first
    /// audio is still buffered, `None` while there is no audio yet.
    pub elapsed_ms: Option<i64>,
}

/// What the audio server registers before it has any audio.
pub struct NewPlayback {
    pub id: String,
    pub name: String,
    pub url: String,
    pub client_ids: Vec<String>,
    pub codec: String,
    pub format: String,
    pub buffer_ms: u32,
    pub chunk_ms: u32,
}

/// Request sent from the control API to the audio server.
pub struct PlaybackRequest {
    pub url: String,
    pub name: String,
    pub client_ids: Vec<String>,
    pub respond_to: oneshot::Sender<Result<Playback, String>>,
}

pub(crate) struct PlaybackEntry {
    pub name: String,
    pub url: String,
    pub client_ids: Vec<String>,
    /// When listeners hear the first sample; `None` until there is audio.
    pub heard_from: Option<Instant>,
}

impl PlaybackEntry {
    pub fn snapshot(&self, id: &str) -> Playback {
        let now = Instant::now();
        Playback {
            id: id.into(),
            name: self.name.clone(),
            url: self.url.clone(),
            client_ids: self.client_ids.clone(),
            status: match self.heard_from {
                Some(_) => PlaybackStatus::Playing,
                None => PlaybackStatus::Starting,
            },
            elapsed_ms: self.heard_from.map(|from| {
                let heard = now.saturating_duration_since(from).as_millis() as i64;
                heard - from.saturating_duration_since(now).as_millis() as i64
            }),
        }
    }
}
