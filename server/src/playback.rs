//! Playback worker: music another application plays on a set of speakers.
//!
//! Like an announcement, a playback is a URL decoded into a temporary stream.
//! Unlike one it is a full source: it replaces the zone's stream until it ends,
//! speakers can join and leave, and announcements play on top of it.

use bytes::Bytes;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};
use tracing::{info, warn};

use sonium_codec::make_encoder;
use sonium_common::config::{ServerConfig, StreamSource};
use sonium_control::playback::{NewPlayback, Playback, PlaybackRequest};
use sonium_control::ws::Event;
use sonium_control::ServerState;
use sonium_protocol::messages::{CodecHeader, Message};

use crate::broadcaster::{self, Broadcaster, BroadcasterRegistry};
use crate::media::{media_codec, play_pcm, play_url, Audience, Output};
use crate::streamreader::{rms_dbfs, stream_chunk_ms};

/// Applications buffer between tracks, so be more patient than with announcements.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const LEVEL_INTERVAL: Duration = Duration::from_millis(100);

/// Spawn the playback worker and return its request channel for
/// [`ServerState::set_playback_backend`].
pub fn spawn_worker(
    registry: Arc<BroadcasterRegistry>,
    state: Arc<ServerState>,
    cfg: ServerConfig,
) -> mpsc::Sender<PlaybackRequest> {
    let (tx, mut rx) = mpsc::channel::<PlaybackRequest>(16);
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let audio = Audio::Url(req.url.clone());
            let result = start(
                req.name,
                req.url,
                req.client_ids,
                audio,
                &registry,
                &state,
                &cfg,
            );
            let _ = req.respond_to.send(result);
        }
    });
    tx
}

enum Audio {
    Url(String),
    #[cfg_attr(not(test), allow(dead_code))]
    Pcm(Box<dyn AsyncRead + Send + Unpin>),
}

fn start(
    name: String,
    url: String,
    client_ids: Vec<String>,
    audio: Audio,
    registry: &Arc<BroadcasterRegistry>,
    state: &Arc<ServerState>,
    cfg: &ServerConfig,
) -> Result<Playback, String> {
    let (codec, fmt, buffer_ms, chunk_ms) = media_codec(state, cfg, &client_ids);
    let chunk_ms = stream_chunk_ms(&StreamSource {
        codec: codec.clone(),
        chunk_ms: Some(chunk_ms),
        ..Default::default()
    });
    let encoder = make_encoder(&codec, fmt).map_err(|e| format!("encoder init failed: {e}"))?;

    let id = format!("play-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let bc = Arc::new(Broadcaster::new(&id, buffer_ms));
    let header = CodecHeader::new(encoder.codec_name(), encoder.codec_header());
    bc.set_codec_header(Bytes::from(Message::CodecHeader(header).encode()));
    broadcaster::register(registry, bc.clone());

    info!(playback = %id, url = %url, clients = ?client_ids, codec = %codec, "Starting playback");
    let playback = state.prepare_playback(NewPlayback {
        id: id.clone(),
        name,
        url,
        client_ids,
        codec,
        format: format!("{}:{}:{}", fmt.rate, fmt.bits, fmt.channels),
        buffer_ms,
        chunk_ms,
    });

    let registry = registry.clone();
    let state = state.clone();
    tokio::spawn(async move {
        let last_level = Mutex::new(Instant::now());
        let output = Output {
            encoder,
            fmt,
            chunk_ms,
            bc: &bc,
        };
        let audience = Audience {
            stall_timeout: STALL_TIMEOUT,
            start: &|heard_in| state.start_playback(&id, heard_in),
            wanted: &|_| state.playback_client_count(&id) > 0,
            level: &|pcm| {
                let mut last = last_level.lock();
                if last.elapsed() >= LEVEL_INTERVAL {
                    *last = Instant::now();
                    state.events().emit(Event::StreamLevel {
                        stream_id: id.clone(),
                        rms_db: rms_dbfs(pcm),
                    });
                }
            },
        };
        let result = match audio {
            Audio::Url(url) => play_url(&url, &id, output, audience).await,
            Audio::Pcm(pcm) => play_pcm(pcm, &id, output, audience).await,
        };
        let error = result.err().map(|e| e.to_string());
        match &error {
            Some(e) => warn!(playback = %id, "Playback failed: {e}"),
            None => info!(playback = %id, "Playback finished"),
        }
        state.end_playback(&id, error);
        broadcaster::unregister(&registry, &id);
    });
    Ok(playback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonium_control::playback::PlaybackStatus;
    use tokio::io::AsyncWriteExt;
    use tokio::time::timeout;

    struct Server {
        registry: Arc<BroadcasterRegistry>,
        state: Arc<ServerState>,
        cfg: ServerConfig,
    }

    impl Server {
        fn new(clients: &[&str]) -> Self {
            let events = Arc::new(sonium_control::EventBus::new());
            let state = Arc::new(ServerState::new(events, None, vec![], vec![]));
            for id in clients {
                let addr = "127.0.0.1:50000".parse().unwrap();
                state.client_connected(*id, "pi", "Sonium", "linux", "x", addr, 4);
            }
            let mut cfg = ServerConfig::default();
            cfg.server.audio.buffer_ms = 100;
            Self {
                registry: broadcaster::new_registry(),
                state,
                cfg,
            }
        }

        fn play(&self, clients: &[&str]) -> (Playback, tokio::io::DuplexStream) {
            let (source, sink) = tokio::io::duplex(1 << 20);
            let clients = clients.iter().map(|c| c.to_string()).collect();
            let (name, url) = ("Music Assistant".into(), "http://ma.local/a.flac".into());
            let audio = Audio::Pcm(Box::new(source));
            let playback = start(
                name,
                url,
                clients,
                audio,
                &self.registry,
                &self.state,
                &self.cfg,
            );
            (playback.unwrap(), sink)
        }

        async fn until(&self, what: &str, done: impl Fn(&ServerState) -> bool) {
            let wait = async {
                while !done(&self.state) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(Duration::from_secs(5), wait).await.expect(what);
        }
    }

    /// 48 kHz, 16-bit stereo.
    fn pcm(ms: usize) -> Vec<u8> {
        vec![0x11; ms * 48 * 4]
    }

    #[tokio::test]
    async fn speakers_switch_over_with_the_first_audio_and_return_at_the_end() {
        let server = Server::new(&["a"]);
        let (playback, mut sink) = server.play(&["a"]);
        assert_eq!(playback.status, PlaybackStatus::Starting);
        let mut audio = broadcaster::lookup(&server.registry, &playback.id)
            .unwrap()
            .subscribe();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let current = server.state.client_stream_id("a");
        assert_eq!(current.as_deref(), Some("default"));

        sink.write_all(&pcm(200)).await.unwrap();
        let id = playback.id.clone();
        server
            .until("switch to the playback", |s| {
                s.client_stream_id("a").as_deref() == Some(&id)
            })
            .await;
        assert!(timeout(Duration::from_secs(1), audio.recv()).await.is_ok());

        drop(sink);
        server
            .until("return to the zone", |s| {
                s.client_stream_id("a").as_deref() == Some("default")
            })
            .await;
        server
            .until("clean up", |s| {
                s.all_playbacks().is_empty() && s.all_streams().len() == 1
            })
            .await;
    }

    #[tokio::test]
    async fn a_source_without_audio_reports_an_error_and_changes_nothing() {
        let server = Server::new(&["a"]);
        let mut events = server.state.events().subscribe();
        let (playback, sink) = server.play(&["a"]);
        drop(sink);
        let error = timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap() {
                    Event::PlaybackFinished { playback_id, error } => {
                        assert_eq!(playback_id, playback.id);
                        break error;
                    }
                    Event::ClientPlaybackChanged { .. } => panic!("the speaker was moved"),
                    _ => {}
                }
            }
        });
        assert!(error.await.unwrap().unwrap().contains("no audio"));
    }

    #[tokio::test]
    async fn stopping_ends_the_source_even_before_it_has_audio() {
        let server = Server::new(&["a"]);
        for has_audio in [false, true] {
            let (playback, mut sink) = server.play(&["a"]);
            if has_audio {
                sink.write_all(&pcm(500)).await.unwrap();
                server
                    .until("start", |s| s.client_stream_id("a").unwrap() != "default")
                    .await;
            }
            assert!(server.state.end_playback(&playback.id, None));
            let closed = async {
                while sink.write_all(&pcm(20)).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(Duration::from_secs(5), closed)
                .await
                .expect("the source is closed");
        }
    }
}
