//! One-shot media worker: announcements, TTS and `play_media`.
//!
//! For each request the worker creates a temporary broadcaster, routes the
//! target clients to it via a runtime stream override, decodes the URL with
//! ffmpeg into paced PCM chunks and, once the audio (plus the clients' buffer)
//! has played out, releases the override so every client returns to its
//! group's stream.

use bytes::Bytes;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};
use tracing::{debug, info, warn};

use sonium_codec::make_encoder;
use sonium_common::config::ServerConfig;
use sonium_common::SampleFormat;
use sonium_control::media::{AnnouncementMode, MediaSession, PlayMediaRequest, CLICKS};
use sonium_control::ServerState;
use sonium_protocol::{
    messages::{CodecHeader, Message, WireChunk},
    Timestamp,
};

use crate::broadcaster::{self, Broadcaster, BroadcasterRegistry};
use crate::duck;
use crate::streamreader::{drain_tail, read_pcm_frame, stream_chunk_ms, FrameRead, Pacer};

/// Silence published before the media starts, so every client has switched
/// streams and re-opened its output before the first real sample is due.
const LEAD_IN_MS: u64 = 300;
/// Extra silence after the end, on top of the stream buffer, before clients
/// are switched back (switching resets the client's jitter buffer).
const TAIL_MARGIN_MS: u64 = 300;
/// Give up if the source produces no audio at all for this long.
const FIRST_AUDIO_TIMEOUT: Duration = Duration::from_secs(20);
/// Give up if an already-playing announcement stalls for this long.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Spawn the media worker and return the request channel for
/// [`ServerState::set_media_backend`].
pub fn spawn_worker(
    registry: Arc<BroadcasterRegistry>,
    state: Arc<ServerState>,
    cfg: ServerConfig,
) -> mpsc::Sender<PlayMediaRequest> {
    let (tx, mut rx) = mpsc::channel::<PlayMediaRequest>(16);
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let result = dispatch(&req, &registry, &state, &cfg);
            let _ = req.respond_to.send(result);
        }
    });
    tx
}

/// Pick duck or replace mode (request override, else `[announcements]`).
fn dispatch(
    req: &PlayMediaRequest,
    registry: &Arc<BroadcasterRegistry>,
    state: &Arc<ServerState>,
    cfg: &ServerConfig,
) -> Result<MediaSession, String> {
    let defaults = &cfg.announcements;
    let mode = req.mode.unwrap_or(defaults.mode);
    if mode == AnnouncementMode::Duck {
        let (plans, fallback) = duck::plan(&req.client_ids, registry, state);
        if !plans.is_empty() {
            if !fallback.is_empty() {
                // Speakers whose music cannot be ducked (idle, missing or not
                // re-encodable) still get the announcement, replacing silence.
                info!(clients = ?fallback, "Using replace mode for clients without duckable music");
                if let Err(e) = start(req.url.clone(), fallback, req.volume, registry, state, cfg) {
                    warn!("Replace-mode fallback failed: {e}");
                }
            }
            let params = duck::DuckParams {
                duck_db: req.duck_db.unwrap_or(defaults.duck_db).clamp(-60.0, 0.0),
                attack_ms: req.attack_ms.unwrap_or(defaults.attack_ms),
                release_ms: req.release_ms.unwrap_or(defaults.release_ms),
            };
            return Ok(duck::start(
                req.url.clone(),
                plans,
                req.volume,
                params,
                registry,
                state,
            ));
        }
    }
    start(
        req.url.clone(),
        req.client_ids.clone(),
        req.volume,
        registry,
        state,
        cfg,
    )
}

/// Codec and format for the temporary stream: reuse the first target's
/// current stream settings so decoders stay the same, else Opus 48 kHz.
pub(crate) fn media_codec(
    state: &ServerState,
    cfg: &ServerConfig,
    client_ids: &[String],
) -> (String, SampleFormat, u32, u32) {
    let base = client_ids
        .iter()
        .find_map(|cid| state.client_group_stream_id(cid))
        .and_then(|sid| cfg.streams.iter().find(|s| s.id == sid))
        .filter(|s| !s.source.starts_with("meta://"));

    let (codec, fmt) = match base {
        Some(s)
            if matches!(s.codec.as_str(), "opus" | "flac" | "pcm")
                && s.sample_format.bits == 16
                && (1..=2).contains(&s.sample_format.channels) =>
        {
            (s.codec.clone(), s.sample_format)
        }
        _ => ("opus".to_owned(), SampleFormat::new(48_000, 16, 2)),
    };
    let (buffer_ms, chunk_ms) = match base {
        Some(s) => (cfg.effective_buffer_ms(s), cfg.effective_chunk_ms(s)),
        None => (cfg.server.audio.buffer_ms, cfg.server.audio.chunk_ms),
    };
    (codec, fmt, buffer_ms, chunk_ms)
}

fn start(
    url: String,
    client_ids: Vec<String>,
    volume: Option<u8>,
    registry: &Arc<BroadcasterRegistry>,
    state: &Arc<ServerState>,
    cfg: &ServerConfig,
) -> Result<MediaSession, String> {
    let (codec, fmt, buffer_ms, chunk_ms) = media_codec(state, cfg, &client_ids);

    let id = format!("media-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let mut stream_cfg = sonium_common::config::StreamSource {
        id: id.clone(),
        codec: codec.clone(),
        sample_format: fmt,
        chunk_ms: Some(chunk_ms),
        buffer_ms: Some(buffer_ms),
        ..Default::default()
    };
    let chunk_ms = stream_chunk_ms(&stream_cfg);
    stream_cfg.chunk_ms = Some(chunk_ms);

    let encoder = make_encoder(&codec, fmt).map_err(|e| format!("encoder init failed: {e}"))?;
    let bc = Arc::new(Broadcaster::new(&id, buffer_ms));
    let header = Message::CodecHeader(CodecHeader::new(
        encoder.codec_name(),
        encoder.codec_header(),
    ));
    bc.set_codec_header(Bytes::from(header.encode()));
    broadcaster::register(registry, bc.clone());

    let session = MediaSession {
        id: id.clone(),
        url: url.clone(),
        client_ids,
        volume,
        mode: AnnouncementMode::Replace,
        started_at: chrono::Utc::now(),
    };
    info!(media = %id, url = %url, clients = ?session.client_ids, codec = %codec, "Starting media playback");

    let registry = registry.clone();
    let state = state.clone();
    let pending = session.clone();
    tokio::spawn(async move {
        let output = Output {
            encoder,
            fmt,
            chunk_ms,
            bc: &bc,
        };
        let audience = Audience {
            stall_timeout: STALL_TIMEOUT,
            start: &|_| {
                state.begin_media(pending.clone());
                true
            },
            wanted: &|started| !started || state.media_client_count(&id) > 0,
            level: &|_| {},
        };
        let result = if url == CLICKS {
            let clicks = click_track(output.fmt);
            play_pcm(clicks.as_slice(), &id, output, audience).await
        } else {
            play_url(&url, &id, output, audience).await
        };
        if let Err(e) = result {
            warn!(media = %id, "Media playback failed: {e}");
        }
        state.end_media(&id);
        broadcaster::unregister(&registry, &id);
        info!(media = %id, "Media playback finished");
    });

    Ok(session)
}

const CLICK_COUNT: usize = 12;
const CLICK_MS: f64 = 12.0;

/// One short click per second as 16-bit PCM. They begin at once and have no
/// pitch to speak of, so that two speakers a few milliseconds apart are heard.
fn click_track(fmt: SampleFormat) -> Vec<u8> {
    let rate = f64::from(fmt.rate);
    let length = (rate * CLICK_MS / 1000.0) as usize;
    let mut pcm = Vec::new();
    for _ in 0..CLICK_COUNT {
        for frame in 0..fmt.rate as usize {
            let sample = if frame < length {
                let t = frame as f64 / rate;
                let tone = (std::f64::consts::TAU * 1800.0 * t).cos();
                (tone * (-t * 400.0).exp() * 0.4 * f64::from(i16::MAX)) as i16
            } else {
                0
            };
            for _ in 0..fmt.channels {
                pcm.extend_from_slice(&sample.to_le_bytes());
            }
        }
    }
    pcm
}

/// Where the audio goes.
pub(crate) struct Output<'a> {
    pub encoder: Box<dyn sonium_codec::Encoder + Send>,
    pub fmt: SampleFormat,
    pub chunk_ms: u32,
    pub bc: &'a Broadcaster,
}

/// Who listens: how the speakers are switched over, and until when.
pub(crate) struct Audience<'a> {
    /// Give up if an already-playing source stalls for this long.
    pub stall_timeout: Duration,
    /// Called once there is audio, with the time until listeners hear it.
    /// Returns `false` if nobody is left to listen.
    pub start: &'a (dyn Fn(Duration) -> bool + Send + Sync),
    /// Whether anybody still listens, before and after the start.
    pub wanted: &'a (dyn Fn(bool) -> bool + Send + Sync),
    /// Receives the PCM of every chunk, to measure its level.
    pub level: &'a (dyn Fn(&[i16]) + Send + Sync),
}

/// Decode a URL with ffmpeg and play it to its end.
pub(crate) async fn play_url(
    url: &str,
    id: &str,
    output: Output<'_>,
    audience: Audience<'_>,
) -> anyhow::Result<()> {
    // ffmpeg decodes any common format (mp3, wav, flac, ogg, aac, HLS...) to
    // raw PCM. Only network protocols are allowed so a URL cannot read local
    // files through playlists or special ffmpeg protocols.
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "http,https,tcp,tls,crypto",
            // Give up on a server that stops sending, in microseconds.
            "-rw_timeout",
            "10000000",
            "-i",
            url,
            "-vn",
            "-ac",
            &output.fmt.channels.to_string(),
            "-ar",
            &output.fmt.rate.to_string(),
            "-f",
            "s16le",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot start ffmpeg (is it installed?): {e}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("ffmpeg has no stdout"))?;
    let stderr_task = tokio::spawn(drain_tail(child.stderr.take(), 4096));

    let result = play_pcm(stdout, id, output, audience).await;

    let _ = child.kill().await;
    let stderr = stderr_task.await.unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        debug!(media = %id, stderr, "ffmpeg reported");
    }
    match result {
        Err(_) if !stderr.is_empty() => Err(anyhow::anyhow!("{url}: {stderr}")),
        Err(e) => Err(anyhow::anyhow!("{url}: {e}")),
        Ok(()) => Ok(()),
    }
}

/// Play raw PCM in real time until it ends or nobody listens any more.
pub(crate) async fn play_pcm(
    mut pcm: impl AsyncRead + Unpin,
    id: &str,
    output: Output<'_>,
    audience: Audience<'_>,
) -> anyhow::Result<()> {
    let Output {
        mut encoder,
        fmt,
        chunk_ms,
        bc,
    } = output;
    let buffer_ms = bc.buffer.ms();
    let frame_samples = fmt.frames_for_ms(f64::from(chunk_ms)) * fmt.channels as usize;
    let mut pcm_buf = vec![0u8; frame_samples * 2];
    let silence = vec![0i16; frame_samples];
    let mut enc_buf = Vec::new();
    let mut pacer = Pacer::new(chunk_ms, buffer_ms);
    let mut filled = 0usize;

    let mut publish = |pcm: &[i16], ts_us: i64| -> anyhow::Result<()> {
        enc_buf.clear();
        encoder
            .encode(pcm, &mut enc_buf)
            .map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        let chunk = WireChunk::new(Timestamp::from_micros(ts_us), enc_buf.clone());
        bc.publish(Bytes::from(Message::WireChunk(chunk).encode()));
        Ok(())
    };

    // Wait for the first decoded audio *before* switching any client, so a
    // broken URL or slow TTS generation never interrupts what is playing.
    let given_up = Instant::now() + FIRST_AUDIO_TIMEOUT;
    loop {
        if !(audience.wanted)(false) {
            return Ok(());
        }
        let check = Some(Duration::from_millis(250));
        match read_pcm_frame(&mut pcm, &mut pcm_buf, &mut filled, check).await {
            FrameRead::Frame => break,
            FrameRead::Idle if Instant::now() < given_up => {}
            FrameRead::Idle => anyhow::bail!("timed out waiting for audio"),
            FrameRead::Eof => anyhow::bail!("no audio decoded"),
            FrameRead::Error(e) => anyhow::bail!("read error: {e}"),
        }
    }
    let mut pending_frame = Some(pcm_buf.clone());

    // Lead-in silence while clients switch over and re-open their output.
    let lead_in_chunks = LEAD_IN_MS.div_ceil(u64::from(chunk_ms));
    let heard_in = lead_in_chunks * u64::from(chunk_ms) + u64::from(buffer_ms);
    if !(audience.start)(Duration::from_millis(heard_in)) {
        return Ok(());
    }
    for _ in 0..lead_in_chunks {
        let ts = pacer.wait_for_slot().await;
        publish(&silence, ts)?;
    }

    let mut last_audio = Instant::now();
    let mut frames = 0u64;

    loop {
        if !(audience.wanted)(true) {
            return Ok(());
        }
        let (slot_ts, wait) = pacer.time_until_slot();
        if pending_frame.is_none() {
            // Give a late read a little grace before filling the slot with
            // silence (the slot stays on the timeline either way).
            let grace = Duration::from_millis(50);
            tokio::select! {
                biased;
                read = read_pcm_frame(&mut pcm, &mut pcm_buf, &mut filled, None) => match read {
                    FrameRead::Frame => {
                        last_audio = Instant::now();
                        pending_frame = Some(pcm_buf.clone());
                    }
                    FrameRead::Eof | FrameRead::Idle => break,
                    FrameRead::Error(e) => {
                        warn!(media = %id, "Media read error: {e}");
                        break;
                    }
                },
                _ = tokio::time::sleep(wait + grace) => {
                    let waited = last_audio.elapsed();
                    if waited > audience.stall_timeout {
                        warn!(media = %id, waited_ms = waited.as_millis(), "Media source stalled; giving up");
                        break;
                    }
                    pacer.advance(slot_ts);
                    publish(&silence, slot_ts)?;
                }
            }
        }
        if let Some(frame) = pending_frame.take() {
            frames += 1;
            let samples: Vec<i16> = frame
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes(*c))
                .collect();
            let ts = pacer.wait_for_slot().await;
            publish(&samples, ts)?;
            (audience.level)(&samples);
        }
    }

    info!(
        media = %id,
        duration_ms = frames * u64::from(chunk_ms),
        "Media decoded"
    );

    // Let the clients play out their buffer before they switch back.
    let tail_chunks = (u64::from(buffer_ms) + TAIL_MARGIN_MS).div_ceil(u64::from(chunk_ms));
    for _ in 0..tail_chunks {
        if !(audience.wanted)(true) {
            break;
        }
        let ts = pacer.wait_for_slot().await;
        publish(&silence, ts)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_come_once_a_second_on_every_channel() {
        for fmt in [
            SampleFormat::new(48_000, 16, 2),
            SampleFormat::new(44_100, 16, 1),
        ] {
            let pcm = click_track(fmt);
            let samples: Vec<i32> = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| i32::from(i16::from_le_bytes(*s)))
                .collect();
            let second = fmt.rate as usize * fmt.channels as usize;
            assert_eq!(samples.len(), CLICK_COUNT * second);
            for click in samples.chunks(second) {
                assert!(click[0] > 10_000, "the click has no sharp start");
                assert_eq!(click[0], click[fmt.channels as usize - 1]);
                assert!(click.iter().all(|s| s.abs() < 16_000), "too loud");
                assert!(click[second / 10..].iter().all(|s| *s == 0));
            }
        }
    }
}
