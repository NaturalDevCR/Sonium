use bytes::Bytes;
use std::io;
use std::sync::Arc;
use std::time::SystemTime;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use sonium_codec::make_encoder;
use sonium_common::config::StreamSource;
use sonium_protocol::{
    messages::{CodecHeader, Message, WireChunk},
    Timestamp,
};

use crate::broadcaster::{Broadcaster, BroadcasterRegistry};
use sonium_control::{state::StreamStatus, ws::Event, ServerState};
use tracing::instrument;

/// Compute RMS level in dBFS for a block of i16 PCM samples.
pub(crate) fn rms_dbfs(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return -90.0;
    }
    let sum: f64 = pcm.iter().map(|s| (*s as f64 / 32768.0).powi(2)).sum();
    let rms = (sum / pcm.len() as f64).sqrt();
    if rms < 1e-9 {
        return -90.0;
    }
    (20.0 * rms.log10()) as f32
}

/// Read PCM from stdin, a named FIFO, TCP, or an external process, encode, and broadcast.
///
/// Source format:
/// - `"-"` — reads from stdin
/// - `meta://id1/id2/id3` — virtual stream: forwards from highest-priority active source
/// - `pipe:///path/to/cmd?arg1&arg2` — spawns child process
/// - `tcp://host:port` — connects to a TCP PCM source
/// - `tcp-listen://host:port` — listens for TCP PCM source connections
/// - `tcp://host:port?mode=server` — Snapcast-style TCP listener
/// - anything else — opens path as a file/FIFO
///
/// Input is raw interleaved i16 LE PCM matching `stream.sample_format`.
#[instrument(skip_all, fields(stream_id = %stream.id))]
pub async fn run(
    bc: Arc<Broadcaster>,
    stream: StreamSource,
    state: Arc<ServerState>,
    registry: Arc<BroadcasterRegistry>,
    reopen_cancel: CancellationToken,
) -> anyhow::Result<()> {
    // Meta streams are a special case — no encoder, just routing.
    if stream.source.starts_with("meta://") {
        return run_meta(stream, bc, state, registry).await;
    }

    let fmt = stream.sample_format;
    let codec = stream.codec.as_str();
    let chunk_ms = stream_chunk_ms(&stream);
    let frame_bytes = validated_pcm_frame_bytes(fmt, chunk_ms)
        .map_err(|error| anyhow::anyhow!("[{}] {error}", stream.id))?;

    let mut encoder = make_encoder(codec, fmt)
        .map_err(|e| anyhow::anyhow!("[{}] encoder init: {e}", stream.id))?;

    let codec_hdr_msg = Message::CodecHeader(CodecHeader::new(
        encoder.codec_name(),
        encoder.codec_header(),
    ));
    bc.set_codec_header(Bytes::from(codec_hdr_msg.encode()));

    info!(
        id     = %stream.id,
        source = %stream.source,
        codec,
        format = %fmt,
        chunk_ms,
        "Stream reader started"
    );

    let mut pcm_buf = vec![0u8; frame_bytes];
    let mut enc_buf: Vec<u8> = Vec::new();

    let idle_timeout = stream
        .idle_timeout_ms
        .map(|ms| Duration::from_millis(ms as u64));
    let silence_on_idle = stream.silence_on_idle;

    if stream.source == "-" {
        let _ = run_reader(
            tokio::io::stdin(),
            &mut *encoder,
            bc,
            &mut pcm_buf,
            &mut enc_buf,
            &stream.id,
            &state,
            idle_timeout,
            silence_on_idle,
            chunk_ms,
        )
        .await;
        Ok(())
    } else if stream.source.starts_with("pipe://") {
        run_pipe(
            &stream.source,
            &mut *encoder,
            bc,
            &mut pcm_buf,
            &mut enc_buf,
            &stream.id,
            &state,
            idle_timeout,
            silence_on_idle,
            chunk_ms,
        )
        .await
    } else if let Some(tcp) = parse_tcp_source(&stream.source)? {
        run_tcp(
            tcp,
            &mut *encoder,
            bc,
            &mut pcm_buf,
            &mut enc_buf,
            &stream.id,
            &state,
            idle_timeout,
            silence_on_idle,
            chunk_ms,
            reopen_cancel,
        )
        .await
    } else {
        run_reopening_reader(
            &stream.source,
            &mut *encoder,
            bc,
            &mut pcm_buf,
            &mut enc_buf,
            &stream.id,
            &state,
            idle_timeout,
            silence_on_idle,
            chunk_ms,
            reopen_cancel,
        )
        .await
    }
}

/// Assigns continuous, real-time paced timestamps to outgoing chunks.
///
/// Mirrors Snapcast's stream readers: each chunk's timestamp is the previous
/// one plus the chunk duration, and a chunk is never published before its
/// timestamp. This throttles sources that deliver faster than real time
/// (plain files, `cat file > fifo`, MPD/Mopidy FIFO outputs, ffmpeg decoding
/// a URL, Icecast burst-on-connect) through normal pipe back-pressure, and
/// removes read-scheduling jitter from the timestamps clients schedule on.
///
/// When the source falls behind (stall, idle gap) or the wall clock jumps by
/// more than `tolerance_us`, the timeline re-anchors to "now".
pub(crate) struct Pacer {
    chunk_us: i64,
    tolerance_us: i64,
    next_ts_us: Option<i64>,
}

impl Pacer {
    pub(crate) fn new(chunk_ms: u32, buffer_ms: u32) -> Self {
        let chunk_us = i64::from(chunk_ms.max(1)) * 1000;
        // Late data is still playable while it arrives within the client
        // buffer, so tolerate up to half of it before re-anchoring.
        let tolerance_us = (i64::from(buffer_ms) * 1000 / 2).clamp(2 * chunk_us, 1_000_000);
        Self {
            chunk_us,
            tolerance_us,
            next_ts_us: None,
        }
    }

    /// Timestamp (µs, server wall clock) for the next chunk given `now_us`.
    pub(crate) fn slot(&self, now_us: i64) -> i64 {
        match self.next_ts_us {
            Some(ts) if now_us - ts <= self.tolerance_us && ts - now_us <= self.tolerance_us => ts,
            _ => now_us,
        }
    }

    /// Mark the slot starting at `ts_us` as used.
    pub(crate) fn advance(&mut self, ts_us: i64) {
        self.next_ts_us = Some(ts_us + self.chunk_us);
    }

    /// Next slot timestamp and how long until it is due.
    pub(crate) fn time_until_slot(&self) -> (i64, Duration) {
        let now = sonium_sync::time_provider::now_us();
        let ts = self.slot(now);
        (ts, Duration::from_micros((ts - now).max(0) as u64))
    }

    /// Wait until the next slot is due and claim it. Returns its timestamp.
    pub(crate) async fn wait_for_slot(&mut self) -> i64 {
        let (ts, wait) = self.time_until_slot();
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        self.advance(ts);
        ts
    }
}

pub(crate) fn stream_chunk_ms(stream: &StreamSource) -> u32 {
    let ms = stream.chunk_ms.unwrap_or(20).clamp(10, 60);
    match stream.codec.as_str() {
        "opus" => match ms {
            10 | 20 | 40 | 60 => ms,
            0..=14 => 10,
            15..=29 => 20,
            30..=49 => 40,
            _ => 60,
        },
        _ => ms,
    }
}

fn validated_pcm_frame_bytes(
    format: sonium_common::SampleFormat,
    chunk_ms: u32,
) -> anyhow::Result<usize> {
    // WireChunk reserves 12 bytes for timestamp and data length inside the
    // protocol's 1 MiB payload ceiling.
    const MAX_PCM_FRAME_BYTES: usize = 1024 * 1024 - 12;
    if format.bits != 16 {
        anyhow::bail!("PCM input must use 16-bit samples");
    }
    let bytes = format
        .frame_bytes_for_ms(chunk_ms)
        .ok_or_else(|| anyhow::anyhow!("PCM frame size overflows this platform"))?;
    if bytes == 0 || bytes > MAX_PCM_FRAME_BYTES {
        anyhow::bail!(
            "PCM frame size must be between 1 and {MAX_PCM_FRAME_BYTES} bytes, got {bytes}"
        );
    }
    Ok(bytes)
}

// ── Meta streams ──────────────────────────────────────────────────────────

async fn run_meta(
    stream: StreamSource,
    bc: Arc<Broadcaster>,
    state: Arc<ServerState>,
    registry: Arc<BroadcasterRegistry>,
) -> anyhow::Result<()> {
    let source_ids: Vec<String> = stream
        .source
        .strip_prefix("meta://")
        .unwrap_or("")
        .split('/')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();

    if source_ids.is_empty() {
        anyhow::bail!("[{}] meta:// source has no stream IDs", stream.id);
    }

    info!(id = %stream.id, sources = ?source_ids, "Starting meta stream");

    // Each source stream forwards its frames into a shared channel, tagged with its priority index.
    struct Tagged {
        idx: usize,
        frame: crate::broadcaster::AudioFrame,
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Tagged>(1024);
    let mut sources: Vec<Option<Arc<Broadcaster>>> = vec![None; source_ids.len()];

    for (idx, source_id) in source_ids.iter().enumerate() {
        // Wait up to 5 s for each source broadcaster to register.
        let source_bc = {
            let mut source_bc = None;
            for _ in 0..50 {
                if let Some(bc) = crate::broadcaster::lookup(&registry, source_id) {
                    source_bc = Some(bc);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            match source_bc {
                Some(bc) => bc,
                None => {
                    warn!(meta = %stream.id, source = %source_id, "Source not found — skipping");
                    continue;
                }
            }
        };

        sources[idx] = Some(source_bc.clone());

        // Borrow codec header from the first (highest-priority) source.
        if idx == 0 {
            let mut attempts = 0;
            while source_bc.codec_header().is_none() && attempts < 50 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                attempts += 1;
            }
            if let Some(hdr) = source_bc.codec_header() {
                bc.set_codec_header(hdr);
            } else {
                warn!(meta = %stream.id, "Primary source has no codec header yet — clients may connect without one");
            }
        }

        let tx = tx.clone();
        let meta_id = stream.id.clone();
        let source_id = source_id.clone();
        tokio::spawn(async move {
            let mut sub = source_bc.subscribe();
            loop {
                match sub.recv().await {
                    Ok(frame) => {
                        if tx.send(Tagged { idx, frame }).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        debug!(meta = %meta_id, source = %source_id, "Lagged, dropped {n} frames");
                    }
                    Err(_) => break,
                }
            }
        });
    }
    drop(tx); // Once all source tasks exit, rx.recv() returns None.

    // "Active" threshold: a source is considered live if it sent a frame
    // within idle_timeout_ms (default 3 s).
    let active_threshold = Duration::from_millis(stream.idle_timeout_ms.unwrap_or(3_000) as u64);
    let mut last_seen: Vec<Option<tokio::time::Instant>> = vec![None; source_ids.len()];
    let mut status = StreamStatus::Idle;
    let mut forwarding: Option<usize> = None;

    loop {
        let tagged = match tokio::time::timeout(active_threshold, rx.recv()).await {
            Ok(Some(tagged)) => tagged,
            Ok(None) => break,
            Err(_) => {
                if status != StreamStatus::Idle {
                    info!(meta = %stream.id, "No source is sending audio; stream idle");
                    status = StreamStatus::Idle;
                    state.set_stream_status(&stream.id, status.clone());
                }
                continue;
            }
        };
        let now = tokio::time::Instant::now();
        last_seen[tagged.idx] = Some(now);

        // The highest-priority (lowest index) source that is playing. An idle
        // source may still send silence (`silence_on_idle`), which is only
        // worth forwarding when nothing better is available.
        let live = |idx: &usize| {
            last_seen[*idx].is_some_and(|seen| now.duration_since(seen) < active_threshold)
        };
        let playing = |idx: &usize| {
            let status = state.stream_status(&source_ids[*idx]);
            status.is_none_or(|status| status == StreamStatus::Playing)
        };
        let sources_by_priority = 0..source_ids.len();
        let playing_idx = sources_by_priority.clone().find(|i| live(i) && playing(i));
        let active_idx = playing_idx.or_else(|| sources_by_priority.clone().find(live));

        if active_idx == Some(tagged.idx) {
            if forwarding != Some(tagged.idx) {
                forwarding = Some(tagged.idx);
                state.follow_stream_metadata(&stream.id, &source_ids[tagged.idx]);
                let header = sources[tagged.idx].as_ref().and_then(|s| s.codec_header());
                if let Some(header) = header.filter(|h| bc.codec_header().as_ref() != Some(h)) {
                    // Another codec or format: listeners need its header
                    // before they can decode the frames that follow.
                    info!(meta = %stream.id, source = %source_ids[tagged.idx], "Source changed codec");
                    bc.set_codec_header(header);
                    state.events().emit(Event::StreamRestarted {
                        stream_id: stream.id.clone(),
                    });
                }
            }
            let source_status = match playing_idx {
                Some(_) => StreamStatus::Playing,
                None => StreamStatus::Idle,
            };
            if status != source_status {
                status = source_status;
                state.set_stream_status(&stream.id, status.clone());
            }
            bc.publish(tagged.frame.wire_bytes);
        }
    }

    state.set_stream_status(&stream.id, StreamStatus::Idle);
    Ok(())
}

// ── TCP helpers ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum TcpMode {
    Connect,
    Listen,
}

#[derive(Debug, Clone)]
struct TcpSource {
    mode: TcpMode,
    addr: String,
}

fn parse_tcp_source(source: &str) -> anyhow::Result<Option<TcpSource>> {
    if let Some(rest) = source.strip_prefix("tcp-listen://") {
        return Ok(Some(TcpSource {
            mode: TcpMode::Listen,
            addr: strip_query(rest).to_owned(),
        }));
    }

    let Some(rest) = source.strip_prefix("tcp://") else {
        return Ok(None);
    };

    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mode = if query
        .split('&')
        .any(|p| matches!(p, "mode=server" | "listen" | "listen=1" | "server=1"))
    {
        TcpMode::Listen
    } else {
        TcpMode::Connect
    };

    if addr.is_empty() {
        anyhow::bail!("TCP source has empty address: {source}");
    }

    Ok(Some(TcpSource {
        mode,
        addr: addr.to_owned(),
    }))
}

fn strip_query(value: &str) -> &str {
    value.split_once('?').map(|(a, _)| a).unwrap_or(value)
}

#[allow(clippy::too_many_arguments)]
async fn run_tcp(
    tcp: TcpSource,
    encoder: &mut (dyn sonium_codec::Encoder + Send),
    bc: Arc<Broadcaster>,
    pcm_buf: &mut [u8],
    enc_buf: &mut Vec<u8>,
    stream_id: &str,
    state: &Arc<ServerState>,
    idle_timeout: Option<Duration>,
    silence_on_idle: bool,
    chunk_ms: u32,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    match tcp.mode {
        TcpMode::Connect => {
            let mut attempt = 0u32;
            loop {
                info!(stream = stream_id, addr = %tcp.addr, "Connecting to TCP source");
                let connect = TcpStream::connect(&tcp.addr);
                match tokio::time::timeout(TCP_CONNECT_TIMEOUT, connect).await {
                    Ok(Ok(socket)) => {
                        let end = run_reader(
                            socket,
                            encoder,
                            bc.clone(),
                            pcm_buf,
                            enc_buf,
                            stream_id,
                            state,
                            idle_timeout,
                            silence_on_idle,
                            chunk_ms,
                        )
                        .await;
                        if end.received_frame() {
                            attempt = 0;
                        }
                        match end {
                            ReaderEnd::Error { error, .. } => {
                                warn!(stream = stream_id, "TCP source ended: {error}")
                            }
                            ReaderEnd::Eof { .. } => {
                                info!(stream = stream_id, "TCP source disconnected")
                            }
                        }
                    }
                    Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidInput => {
                        anyhow::bail!("[{stream_id}] connect {}: {error}", tcp.addr);
                    }
                    Ok(Err(error)) => {
                        state.note_source_error(stream_id, format!("{}: {error}", tcp.addr));
                        warn!(stream = stream_id, addr = %tcp.addr, "Cannot connect to TCP source: {error}")
                    }
                    Err(_) => {
                        state.note_source_error(stream_id, format!("{}: no answer", tcp.addr));
                        warn!(stream = stream_id, addr = %tcp.addr, "TCP source connection timed out")
                    }
                }
                if !wait_before_reopen(stream_id, state, &mut attempt, &cancel).await {
                    return Ok(());
                }
            }
        }
        TcpMode::Listen => {
            let listener = TcpListener::bind(&tcp.addr)
                .await
                .map_err(|e| anyhow::anyhow!("[{stream_id}] bind {}: {e}", tcp.addr))?;
            info!(stream = stream_id, addr = %tcp.addr, "Listening for TCP source");

            loop {
                let (socket, peer) = accept_retrying("TCP source", || listener.accept()).await;
                info!(stream = stream_id, %peer, "TCP source connected");
                if let ReaderEnd::Error { error: e, .. } = run_reader(
                    socket,
                    encoder,
                    bc.clone(),
                    pcm_buf,
                    enc_buf,
                    stream_id,
                    state,
                    idle_timeout,
                    silence_on_idle,
                    chunk_ms,
                )
                .await
                {
                    warn!(stream = stream_id, %peer, "TCP source ended: {e}");
                }
                info!(stream = stream_id, %peer, "TCP source disconnected; waiting for next sender");
            }
        }
    }
}

/// Accept the next connection, riding out transient errors.
///
/// `accept` fails when the process runs out of file descriptors or a peer
/// gives up early. Neither is a reason to stop listening.
pub(crate) async fn accept_retrying<T, F, Fut>(what: &str, mut accept: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = io::Result<T>>,
{
    loop {
        match accept().await {
            Ok(accepted) => return accepted,
            Err(error) => {
                warn!("Cannot accept {what} connection, retrying: {error}");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
            }
        }
    }
}

const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Read `reader` to its end, keeping only the last `limit` bytes.
///
/// A child process whose stderr is closed or left unread dies or blocks once
/// it has logged enough, so its stderr has to be drained for as long as it runs.
pub(crate) async fn drain_tail<R: AsyncRead + Unpin>(reader: Option<R>, limit: usize) -> Vec<u8> {
    let mut tail = Vec::new();
    let Some(mut reader) = reader else {
        return tail;
    };
    let mut buf = [0u8; 4096];
    while let Ok(n @ 1..) = reader.read(&mut buf).await {
        tail.extend_from_slice(&buf[..n]);
        let excess = tail.len().saturating_sub(limit);
        tail.drain(..excess);
    }
    tail
}

// ── Pipe (child process) ──────────────────────────────────────────────────

/// Format: `pipe:///absolute/path/to/command?arg1&arg2&arg3`
#[allow(clippy::too_many_arguments)]
async fn run_pipe(
    uri: &str,
    encoder: &mut (dyn sonium_codec::Encoder + Send),
    bc: Arc<Broadcaster>,
    pcm_buf: &mut [u8],
    enc_buf: &mut Vec<u8>,
    stream_id: &str,
    state: &Arc<ServerState>,
    idle_timeout: Option<Duration>,
    silence_on_idle: bool,
    chunk_ms: u32,
) -> anyhow::Result<()> {
    let (cmd, args) = parse_pipe_uri(uri)?;

    let mut restart_count: u64 = 0;

    loop {
        info!(stream = stream_id, command = %cmd, args = ?args, restart_count, "Starting external audio source");

        let spawned = Command::new(&cmd)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                // The command may be installed or its disk mounted later.
                restart_count = restart_count.saturating_add(1);
                let delay = pipe_restart_delay(restart_count);
                warn!(
                    stream = stream_id,
                    command = %cmd,
                    retry_in_ms = delay.as_millis(),
                    "Cannot start external audio source: {e}"
                );
                state.set_stream_recovering(
                    stream_id,
                    u32::try_from(restart_count).unwrap_or(u32::MAX),
                    delay.as_millis() as u64,
                );
                tokio::time::sleep(delay).await;
                continue;
            }
        };

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("[{stream_id}] no stdout from child"))?;

        // Drain stderr for as long as the child runs, keeping the last 8 KiB.
        let stderr_task = tokio::spawn(drain_tail(child.stderr.take(), 8192));

        let result = run_reader(
            stdout,
            encoder,
            bc.clone(),
            pcm_buf,
            enc_buf,
            stream_id,
            state,
            idle_timeout,
            silence_on_idle,
            chunk_ms,
        )
        .await;

        let received_frame = result.received_frame();

        // Output usually ends just before the process does.
        let exit = tokio::time::timeout(CHILD_EXIT_GRACE, child.wait()).await;
        if exit.is_err() {
            info!(
                stream = stream_id,
                "Stopping external audio source after input ended"
            );
            let _ = child.kill().await;
        }
        // A process it left behind may hold stderr open forever.
        let stderr = tokio::time::timeout(CHILD_EXIT_GRACE, stderr_task).await;
        match exit {
            Ok(Ok(status)) if !status.success() => {
                let stderr = stderr.ok().and_then(Result::ok).unwrap_or_default();
                let stderr = String::from_utf8_lossy(&stderr);
                // The reason is usually at the end.
                let reason = stderr
                    .trim()
                    .lines()
                    .last()
                    .map(|line| line.chars().take(300).collect());
                let reason: String = reason.unwrap_or_else(|| status.to_string());
                state.note_source_error(stream_id, format!("{cmd}: {reason}"));
                warn!(stream = stream_id, %status, stderr = %stderr.trim(), "External audio source exited");
            }
            Ok(Err(e)) => warn!(
                stream = stream_id,
                "Error checking external audio source: {e}"
            ),
            _ => {}
        }

        match result {
            ReaderEnd::Error { error: e, .. } => {
                warn!(
                    stream = stream_id,
                    "Audio source read failed; restarting external process: {e}"
                );
            }
            ReaderEnd::Eof { .. } => {
                warn!(
                    stream = stream_id,
                    "Audio source closed; restarting external process"
                );
            }
        }

        state.set_stream_status(stream_id, StreamStatus::Idle);
        if received_frame {
            restart_count = 0;
        }
        restart_count = restart_count.saturating_add(1);
        let restart_delay = pipe_restart_delay(restart_count);
        info!(
            stream = stream_id,
            restart_in_ms = restart_delay.as_millis(),
            "Waiting before restarting external audio source"
        );
        tokio::time::sleep(restart_delay).await;
    }
}

/// `%26` stands for an `&` inside of an argument, and `%25` for the percent sign of a literal
/// `%26`. Everything else stays as it is, because arguments are often addresses themselves.
fn decode_pipe_arg(arg: &str) -> String {
    let mut parts = arg.split("%25");
    let first = parts.next().unwrap_or_default().replace("%26", "&");
    parts.fold(first, |text, part| {
        let literal = part.starts_with("25") || part.starts_with("26");
        text + if literal { "%" } else { "%25" } + &part.replace("%26", "&")
    })
}

/// How long a child process gets to exit, and its output to close, on its own.
const CHILD_EXIT_GRACE: Duration = Duration::from_millis(500);

fn pipe_restart_delay(attempt: u64) -> Duration {
    Duration::from_secs(attempt.saturating_mul(2).min(30))
}

fn parse_pipe_uri(uri: &str) -> anyhow::Result<(String, Vec<String>)> {
    let rest = uri
        .strip_prefix("pipe://")
        .ok_or_else(|| anyhow::anyhow!("not a pipe:// URI: {uri}"))?;

    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };

    if path.is_empty() {
        anyhow::bail!("pipe:// URI has empty command path: {uri}");
    }

    let args: Vec<String> = query
        .map(|q| q.split('&').map(decode_pipe_arg).collect())
        .unwrap_or_default();

    Ok((path.to_owned(), args))
}

// ── File/FIFO reopen supervision ─────────────────────────────────────────

const REOPEN_BACKOFF_INITIAL: Duration = Duration::from_millis(50);
const REOPEN_BACKOFF_MAX: Duration = Duration::from_secs(2);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

type PathReader = Box<dyn AsyncRead + Send + Unpin>;

struct OpenedPathSource {
    reader: PathReader,
    kind: PathSourceKind,
}

enum PathSourceKind {
    Fifo,
    Regular(FileFingerprint),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    /// Portable replacement identity for platforms without a Unix inode.
    created: Option<SystemTime>,
    #[cfg(unix)]
    inode: u64,
}

/// Reopen a path-backed source after EOF or a recoverable read/open failure.
///
/// This is intentionally used only for ordinary paths. Stdin, TCP, and
/// `pipe://` sources retain their own source-specific lifecycle semantics.
#[allow(clippy::too_many_arguments)]
async fn run_reopening_reader(
    source: &str,
    encoder: &mut (dyn sonium_codec::Encoder + Send),
    bc: Arc<Broadcaster>,
    pcm_buf: &mut [u8],
    enc_buf: &mut Vec<u8>,
    stream_id: &str,
    state: &Arc<ServerState>,
    idle_timeout: Option<Duration>,
    silence_on_idle: bool,
    chunk_ms: u32,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    if source.trim().is_empty() {
        state.set_stream_status(stream_id, StreamStatus::Error);
        anyhow::bail!("[{stream_id}] file/FIFO source path is empty");
    }

    let mut attempt = 0u32;
    loop {
        let open = tokio::select! {
            result = open_file_source(source) => result,
            _ = cancel.cancelled() => return Ok(()),
        };

        match open {
            Ok(opened) => {
                let end = tokio::select! {
                    end = run_reader(
                        opened.reader,
                        encoder,
                        bc.clone(),
                        pcm_buf,
                        enc_buf,
                        stream_id,
                        state,
                        idle_timeout,
                        silence_on_idle,
                        chunk_ms,
                    ) => end,
                    _ = cancel.cancelled() => return Ok(()),
                };
                let received_frame = end.received_frame();
                match end {
                    ReaderEnd::Eof { .. } => {
                        info!(stream = stream_id, "File/FIFO input closed; reopening");
                    }
                    ReaderEnd::Error { error, .. } if terminal_source_error(&error) => {
                        state.set_stream_status(stream_id, StreamStatus::Error);
                        return Err(anyhow::anyhow!(
                            "[{stream_id}] terminal read error from {source}: {error}"
                        ));
                    }
                    ReaderEnd::Error { error, .. } => {
                        warn!(
                            stream = stream_id,
                            "File/FIFO read error; reopening: {error}"
                        );
                    }
                }

                if received_frame {
                    attempt = 0;
                }

                match opened.kind {
                    PathSourceKind::Fifo => {}
                    PathSourceKind::Regular(fingerprint) => {
                        if !wait_for_regular_source_change(
                            source,
                            &fingerprint,
                            stream_id,
                            state,
                            &mut attempt,
                            &cancel,
                        )
                        .await?
                        {
                            return Ok(());
                        }
                        // The wait for the change was the back-off.
                        continue;
                    }
                }
            }
            Err(error) if terminal_source_error(&error) => {
                state.set_stream_status(stream_id, StreamStatus::Error);
                return Err(anyhow::anyhow!(
                    "[{stream_id}] cannot open {source}: {error}"
                ));
            }
            Err(error) => {
                warn!(
                    stream = stream_id,
                    "File/FIFO open failed; reopening: {error}"
                );
            }
        }

        if !wait_before_reopen(stream_id, state, &mut attempt, &cancel).await {
            return Ok(());
        }
    }
}

async fn wait_before_reopen(
    stream_id: &str,
    state: &Arc<ServerState>,
    attempt: &mut u32,
    cancel: &CancellationToken,
) -> bool {
    *attempt = attempt.saturating_add(1);
    let retry = reopen_backoff(*attempt);
    state.set_stream_recovering(stream_id, *attempt, retry.as_millis() as u64);
    info!(
        stream = stream_id,
        attempt = *attempt,
        retry_in_ms = retry.as_millis(),
        "Waiting to reopen audio input"
    );
    tokio::select! {
        _ = tokio::time::sleep(retry) => true,
        _ = cancel.cancelled() => false,
    }
}

async fn wait_for_regular_source_change(
    source: &str,
    fingerprint: &FileFingerprint,
    stream_id: &str,
    state: &Arc<ServerState>,
    attempt: &mut u32,
    cancel: &CancellationToken,
) -> anyhow::Result<bool> {
    loop {
        if !wait_before_reopen(stream_id, state, attempt, cancel).await {
            return Ok(false);
        }

        match regular_file_fingerprint(source).await {
            Ok(Some(current)) if current != *fingerprint => return Ok(true),
            Ok(Some(_)) => continue,
            // Removal is a source change. The next open will retain its
            // recoverable NotFound behavior until a producer recreates it.
            Ok(None) => return Ok(true),
            Err(error) if terminal_source_error(&error) => {
                state.set_stream_status(stream_id, StreamStatus::Error);
                return Err(anyhow::anyhow!(
                    "[{stream_id}] cannot inspect {source}: {error}"
                ));
            }
            Err(error) => {
                warn!(
                    stream = stream_id,
                    "File change check failed; reopening: {error}"
                );
                return Ok(true);
            }
        }
    }
}

async fn open_file_source(source: &str) -> io::Result<OpenedPathSource> {
    let metadata = tokio::fs::metadata(source).await?;
    if metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "source path is a directory",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;

        if metadata.file_type().is_fifo() {
            let reader = tokio::net::unix::pipe::OpenOptions::new().open_receiver(source)?;
            return Ok(OpenedPathSource {
                reader: Box::new(reader),
                kind: PathSourceKind::Fifo,
            });
        }
    }

    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "source path is neither a regular file nor FIFO",
        ));
    }

    let fingerprint = FileFingerprint::from_metadata(&metadata);
    let file = tokio::fs::File::open(source).await?;
    Ok(OpenedPathSource {
        reader: Box::new(file),
        kind: PathSourceKind::Regular(fingerprint),
    })
}

async fn regular_file_fingerprint(source: &str) -> io::Result<Option<FileFingerprint>> {
    match tokio::fs::metadata(source).await {
        Ok(metadata) if metadata.is_file() => Ok(Some(FileFingerprint::from_metadata(&metadata))),
        Ok(metadata) if metadata.is_dir() => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "source path is a directory",
        )),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "source path is no longer a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl FileFingerprint {
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                metadata.ino()
            },
        }
    }
}

fn terminal_source_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::InvalidData
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::TooManyLinks
            | io::ErrorKind::InvalidFilename
            | io::ErrorKind::Unsupported
    ) || is_symlink_loop(error)
}

fn is_symlink_loop(error: &io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const ELOOP: i32 = 40;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    const ELOOP: i32 = 62;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    const ELOOP: i32 = -1;

    error.raw_os_error() == Some(ELOOP)
}

fn reopen_backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(5);
    REOPEN_BACKOFF_INITIAL
        .checked_mul(1_u32 << shift)
        .unwrap_or(REOPEN_BACKOFF_MAX)
        .min(REOPEN_BACKOFF_MAX)
}

// ── Core read loop (with idle detection) ─────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn run_reader<R: AsyncRead + Unpin>(
    mut src: R,
    encoder: &mut (dyn sonium_codec::Encoder + Send),
    bc: Arc<Broadcaster>,
    pcm_buf: &mut [u8],
    enc_buf: &mut Vec<u8>,
    stream_id: &str,
    state: &Arc<ServerState>,
    idle_timeout: Option<Duration>,
    silence_on_idle: bool,
    chunk_ms: u32,
) -> ReaderEnd {
    let silence_pcm: Vec<i16> = vec![0i16; pcm_buf.len() / 2];
    let mut is_idle = false;
    let level_interval = tokio::time::Duration::from_millis(100);
    let mut last_level = tokio::time::Instant::now()
        .checked_sub(level_interval)
        .unwrap_or_else(tokio::time::Instant::now);
    let mut pcm_filled = 0usize;
    let mut received_frame = false;
    let mut pacer = Pacer::new(chunk_ms, bc.buffer.ms());

    loop {
        // ── Try to read one frame ─────────────────────────────────────────
        let read_ok: bool = if let Some(dur) = idle_timeout {
            match read_pcm_frame(&mut src, pcm_buf, &mut pcm_filled, Some(dur)).await {
                FrameRead::Frame => true,
                FrameRead::Eof => {
                    info!(stream = stream_id, "Audio input closed");
                    return ReaderEnd::Eof { received_frame };
                }
                FrameRead::Error(e) => {
                    warn!(stream = stream_id, "Audio input read error: {e}");
                    return ReaderEnd::Error {
                        error: e,
                        received_frame,
                    };
                }
                FrameRead::Idle => {
                    // No data within idle_timeout → go idle.
                    if !is_idle {
                        is_idle = true;
                        state.set_stream_status(stream_id, StreamStatus::Idle);
                        info!(
                            stream = stream_id,
                            idle_after_ms = dur.as_millis(),
                            "No audio data received; stream idle"
                        );
                    }

                    if silence_on_idle {
                        // Emit paced silence frames until data returns.
                        loop {
                            let (silence_ts, silence_wait) = pacer.time_until_slot();
                            tokio::select! {
                                biased;
                                result = read_pcm_frame(&mut src, pcm_buf, &mut pcm_filled, None) => {
                                    match result {
                                        FrameRead::Frame => {
                                            // Data resumed — break out of silence loop,
                                            // fall through to encode below.
                                        }
                                        FrameRead::Eof => {
                                            info!(stream = stream_id, "Audio input closed while idle");
                                            return ReaderEnd::Eof { received_frame };
                                        }
                                        FrameRead::Error(e) => {
                                            warn!(stream = stream_id, "Audio input read error while idle: {e}");
                                            return ReaderEnd::Error {
                                                error: e,
                                                received_frame,
                                            };
                                        }
                                        FrameRead::Idle => unreachable!("idle is disabled while waiting for resumed audio"),
                                    }
                                    break; // exit silence loop, encode the received frame
                                }
                                _ = tokio::time::sleep(silence_wait) => {
                                    pacer.advance(silence_ts);
                                    enc_buf.clear();
                                    if encoder.encode(&silence_pcm, enc_buf).is_ok() {
                                        let chunk = WireChunk::new(Timestamp::from_micros(silence_ts), enc_buf.clone());
                                        bc.publish(Bytes::from(Message::WireChunk(chunk).encode()));
                                    }
                                }
                            }
                        }
                        true
                    } else {
                        // No frame was read, so stay idle and retry the read.
                        false
                    }
                }
            }
        } else {
            match read_pcm_frame(&mut src, pcm_buf, &mut pcm_filled, None).await {
                FrameRead::Frame => true,
                FrameRead::Eof => {
                    info!(stream = stream_id, "Audio input closed");
                    return ReaderEnd::Eof { received_frame };
                }
                FrameRead::Error(e) => {
                    warn!(stream = stream_id, "Audio input read error: {e}");
                    return ReaderEnd::Error {
                        error: e,
                        received_frame,
                    };
                }
                FrameRead::Idle => unreachable!("idle is disabled for blocking reads"),
            }
        };

        if !read_ok {
            continue;
        }
        let first_frame = !received_frame;
        received_frame = true;

        // ── Transition unopened/idle/recovering → playing ─────────────────
        if first_frame || is_idle {
            is_idle = false;
            state.set_stream_status(stream_id, StreamStatus::Playing);
            info!(stream = stream_id, "Audio frame received; stream playing");
        }

        // ── Encode and broadcast ──────────────────────────────────────────
        let pcm: Vec<i16> = pcm_buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();

        enc_buf.clear();
        if let Err(e) = encoder.encode(&pcm, enc_buf) {
            warn!("[{stream_id}] Encode error: {e}");
            continue;
        }

        // Pace to real time and stamp with the continuous timeline.
        let ts_us = pacer.wait_for_slot().await;
        let chunk = WireChunk::new(Timestamp::from_micros(ts_us), enc_buf.clone());
        debug!(
            stream = stream_id,
            bytes = enc_buf.len(),
            "Broadcasting frame"
        );
        bc.publish(Bytes::from(Message::WireChunk(chunk).encode()));

        // ── VU meter: emit StreamLevel ~10×/s ────────────────────────────
        let now = tokio::time::Instant::now();
        if now.duration_since(last_level) >= level_interval {
            last_level = now;
            let rms_db = rms_dbfs(&pcm);
            state.events().emit(Event::StreamLevel {
                stream_id: stream_id.to_owned(),
                rms_db,
            });
        }
    }
}

enum ReaderEnd {
    Eof {
        received_frame: bool,
    },
    Error {
        error: io::Error,
        received_frame: bool,
    },
}

impl ReaderEnd {
    fn received_frame(&self) -> bool {
        match self {
            Self::Eof { received_frame } | Self::Error { received_frame, .. } => *received_frame,
        }
    }
}

pub(crate) enum FrameRead {
    Frame,
    Idle,
    Eof,
    Error(io::Error),
}

pub(crate) async fn read_pcm_frame<R: AsyncReadExt + Unpin>(
    src: &mut R,
    pcm_buf: &mut [u8],
    filled: &mut usize,
    idle_timeout: Option<Duration>,
) -> FrameRead {
    while *filled < pcm_buf.len() {
        let read = src.read(&mut pcm_buf[*filled..]);
        let result = if let Some(timeout) = idle_timeout {
            match tokio::time::timeout(timeout, read).await {
                Ok(result) => result,
                Err(_) => return FrameRead::Idle,
            }
        } else {
            read.await
        };

        match result {
            Ok(0) => {
                *filled = 0;
                return FrameRead::Eof;
            }
            Ok(n) => *filled += n,
            Err(e) => {
                *filled = 0;
                return FrameRead::Error(e);
            }
        }
    }

    *filled = 0;
    FrameRead::Frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonium_common::config::ServerConfig;
    use std::path::Path;
    use tokio::io::AsyncWriteExt;
    use tokio::sync::broadcast;
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn an_argument_of_a_pipe_can_contain_the_separator() {
        let (command, args) =
            parse_pipe_uri("pipe:///usr/bin/ffmpeg?-i&http://r/?a=1%26b=2&x%2526y%20z&-").unwrap();
        assert_eq!(command, "/usr/bin/ffmpeg");
        assert_eq!(args, ["-i", "http://r/?a=1&b=2", "x%26y%20z", "-"]);
    }

    #[test]
    fn pcm_frame_allocation_rejects_overflow_and_protocol_oversize() {
        assert_eq!(
            validated_pcm_frame_bytes(sonium_common::SampleFormat::new(48_000, 16, 2), 20).unwrap(),
            3_840
        );
        assert!(validated_pcm_frame_bytes(
            sonium_common::SampleFormat::new(u32::MAX, u16::MAX, u16::MAX),
            u32::MAX,
        )
        .is_err());
        assert!(
            validated_pcm_frame_bytes(sonium_common::SampleFormat::new(192_000, 16, 64), 60,)
                .is_err()
        );
    }

    #[tokio::test]
    async fn idle_reader_without_silence_waits_for_a_real_frame_before_playing() {
        let (reader, mut writer) = tokio::io::duplex(64);
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let mut events = state.events().subscribe();
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reader(
                reader,
                &mut *encoder,
                Arc::new(Broadcaster::new("default", 1000)),
                &mut pcm_buf,
                &mut enc_buf,
                "default",
                &task_state,
                Some(Duration::from_millis(20)),
                false,
                10,
            )
            .await
        });

        wait_for_stream_status(&mut events, StreamStatus::Idle).await;
        assert!(
            timeout(
                Duration::from_millis(50),
                wait_for_stream_status(&mut events, StreamStatus::Playing,)
            )
            .await
            .is_err(),
            "an idle timeout must not turn an unfilled PCM buffer into playing"
        );

        writer.write_all(&[1u8; 16]).await.unwrap();
        wait_for_stream_status(&mut events, StreamStatus::Playing).await;
        drop(writer);
        timeout(Duration::from_secs(1), task)
            .await
            .expect("reader should stop after its writer closes")
            .unwrap();
    }

    #[tokio::test]
    async fn meta_stream_announces_playing_only_after_forwarding_a_real_frame() {
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        state.register_stream(
            "meta-test",
            None,
            "pcm",
            "800Hz/16bit/1ch",
            "meta://source-test",
            1000,
            false,
            10,
            false,
            None,
            false,
        );
        let registry = crate::broadcaster::new_registry();
        let source = Arc::new(Broadcaster::new("source-test", 1000));
        source.set_codec_header(Bytes::from_static(b"codec-header"));
        crate::broadcaster::register(&registry, source.clone());
        let output = Arc::new(Broadcaster::new("meta-test", 1000));
        let mut audio = output.subscribe();
        let mut events = state.events().subscribe();
        let stream = StreamSource {
            id: "meta-test".into(),
            source: "meta://source-test".into(),
            ..StreamSource::default()
        };
        let task = tokio::spawn(run_meta(stream, output, state, registry));
        let publisher = tokio::spawn(async move {
            loop {
                source.publish(Bytes::from_static(b"real-frame"));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });

        let frame = timeout(Duration::from_secs(1), audio.recv())
            .await
            .expect("meta stream should forward its source")
            .unwrap();
        assert_eq!(frame.wire_bytes, Bytes::from_static(b"real-frame"));
        wait_for_stream_status(&mut events, StreamStatus::Playing).await;

        publisher.abort();
        task.abort();
    }

    #[cfg(unix)]
    fn create_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo must be available on Unix test hosts");
        assert!(status.success());
    }

    #[test]
    fn pacer_produces_continuous_timeline() {
        let mut pacer = Pacer::new(20, 200);
        let t0 = 1_000_000_000;
        assert_eq!(pacer.slot(t0), t0);
        pacer.advance(t0);
        // Source delivered early: keep the timeline (caller waits).
        assert_eq!(pacer.slot(t0 + 5_000), t0 + 20_000);
        pacer.advance(t0 + 20_000);
        // Slightly late data stays on the timeline (within tolerance).
        assert_eq!(pacer.slot(t0 + 90_000), t0 + 40_000);
    }

    #[test]
    fn pacer_reanchors_after_stall_or_clock_jump() {
        let mut pacer = Pacer::new(20, 200);
        let t0 = 1_000_000_000;
        pacer.advance(t0);
        // 100 ms tolerance (half of 200 ms buffer) exceeded -> re-anchor.
        assert_eq!(pacer.slot(t0 + 500_000), t0 + 500_000);
        // Wall clock stepped backwards -> re-anchor instead of sleeping.
        assert_eq!(pacer.slot(t0 - 10_000_000), t0 - 10_000_000);
    }

    #[test]
    fn pacer_tolerance_is_bounded() {
        assert_eq!(Pacer::new(20, 10).tolerance_us, 40_000);
        assert_eq!(Pacer::new(20, 60_000).tolerance_us, 1_000_000);
    }

    #[tokio::test]
    async fn pacer_throttles_fast_source_to_real_time() {
        let mut pacer = Pacer::new(10, 200);
        let started = std::time::Instant::now();
        let mut stamps = Vec::new();
        for _ in 0..10 {
            stamps.push(pacer.wait_for_slot().await);
        }
        // 10 chunks of 10 ms: the last one is due ~90 ms after the first.
        assert!(started.elapsed() >= Duration::from_millis(85));
        for pair in stamps.windows(2) {
            assert_eq!(pair[1] - pair[0], 10_000);
        }
    }

    #[tokio::test]
    async fn read_pcm_frame_preserves_partial_data_after_idle() {
        let (mut source, mut sink) = tokio::io::duplex(16);
        let mut pcm = [0u8; 8];
        let mut filled = 0usize;

        sink.write_all(&[1, 2, 3, 4]).await.unwrap();
        match read_pcm_frame(
            &mut source,
            &mut pcm,
            &mut filled,
            Some(Duration::from_millis(5)),
        )
        .await
        {
            FrameRead::Idle => {}
            _ => panic!("expected idle with a partial frame"),
        }

        assert_eq!(filled, 4);

        sink.write_all(&[5, 6, 7, 8]).await.unwrap();
        match read_pcm_frame(&mut source, &mut pcm, &mut filled, None).await {
            FrameRead::Frame => {}
            _ => panic!("expected complete frame"),
        }

        assert_eq!(filled, 0);
        assert_eq!(pcm, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[tokio::test]
    async fn reopening_file_reader_waits_for_a_change_before_replaying() {
        // This catches reopening a regular file at byte offset zero after EOF.
        // The test waits for a second recovery attempt, rather than racing the
        // first 50 ms delay, and asserts no duplicate audio was broadcast.
        let path = std::env::temp_dir().join(format!("sonium-reopen-{}", uuid::Uuid::new_v4()));
        let replacement_path = path.with_extension("replacement");
        let first = vec![0x11; 16];
        let replacement = vec![0x22; 16];
        std::fs::write(&path, &first).unwrap();

        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        state.register_stream(
            "reopen-test",
            None,
            "pcm",
            "800Hz/16bit/1ch",
            path.to_string_lossy(),
            1000,
            false,
            10,
            false,
            None,
            false,
        );

        let bc = Arc::new(Broadcaster::new("reopen-test", 1000));
        let mut audio = bc.subscribe();
        let mut events = state.events().subscribe();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_state = state.clone();
        let task_bc = bc.clone();
        let task_path = path.to_string_lossy().to_string();

        let task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reopening_reader(
                &task_path,
                &mut *encoder,
                task_bc,
                &mut pcm_buf,
                &mut enc_buf,
                "reopen-test",
                &task_state,
                None,
                false,
                10,
                task_cancel,
            )
            .await
        });

        let first_frame = timeout(Duration::from_secs(1), audio.recv())
            .await
            .expect("initial file frame should be published")
            .unwrap();
        assert!(first_frame.wire_bytes.ends_with(&first));

        loop {
            match timeout(Duration::from_secs(1), events.recv())
                .await
                .expect("EOF should publish a recovery status")
                .unwrap()
            {
                Event::StreamStatus {
                    status: StreamStatus::Recovering,
                    ..
                } => break,
                _ => continue,
            }
        }

        let stream = state
            .all_streams()
            .into_iter()
            .find(|stream| stream.id == "reopen-test")
            .unwrap();
        assert_eq!(stream.status, StreamStatus::Recovering);
        assert_eq!(
            stream.recovery,
            Some(sonium_control::state::StreamRecovery {
                attempt: 1,
                retry_in_ms: 50,
            })
        );

        loop {
            match timeout(Duration::from_secs(1), events.recv())
                .await
                .expect("unchanged file should schedule another recovery attempt")
                .unwrap()
            {
                Event::StreamStatus {
                    status: StreamStatus::Recovering,
                    ..
                } => {
                    let stream = state
                        .all_streams()
                        .into_iter()
                        .find(|stream| stream.id == "reopen-test")
                        .unwrap();
                    if stream
                        .recovery
                        .as_ref()
                        .is_some_and(|recovery| recovery.attempt >= 2)
                    {
                        break;
                    }
                }
                _ => continue,
            }
        }
        assert!(
            audio.try_recv().is_err(),
            "unchanged regular files must not be replayed from byte offset zero"
        );

        std::fs::write(&replacement_path, &replacement).unwrap();
        let original_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let preserved_mtime = std::fs::File::open(&replacement_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(original_mtime))
            .is_ok();
        // Windows cannot rename over an existing destination. The supervisor
        // cannot observe this synchronous remove+rename pair until we await.
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&replacement_path, &path).unwrap();
        if preserved_mtime {
            assert_eq!(
                std::fs::metadata(&path).unwrap().modified().unwrap(),
                original_mtime
            );
        }

        let replacement_frame = timeout(Duration::from_secs(1), audio.recv())
            .await
            .expect("replacement file frame should be published")
            .unwrap();
        assert!(replacement_frame.wire_bytes.ends_with(&replacement));

        loop {
            match timeout(Duration::from_secs(1), events.recv())
                .await
                .expect("replacement EOF should begin a fresh recovery sequence")
                .unwrap()
            {
                Event::StreamStatus {
                    status: StreamStatus::Recovering,
                    ..
                } => {
                    let stream = state
                        .all_streams()
                        .into_iter()
                        .find(|stream| stream.id == "reopen-test")
                        .unwrap();
                    if stream
                        .recovery
                        .as_ref()
                        .is_some_and(|recovery| recovery.attempt == 1)
                    {
                        break;
                    }
                }
                _ => continue,
            }
        }

        cancel.cancel();
        timeout(Duration::from_secs(1), task)
            .await
            .expect("cancellation should interrupt reopening backoff")
            .unwrap()
            .unwrap();

        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fifo_open_without_a_writer_is_nonblocking_and_reader_cancellation_is_prompt() {
        // This catches tokio::fs::File::open: it uses spawn_blocking and blocks
        // in open(2) until a FIFO writer exists, even after its future is dropped.
        let path = std::env::temp_dir().join(format!("sonium-fifo-{}", uuid::Uuid::new_v4()));
        create_fifo(&path);

        let fifo_source = path.to_string_lossy().into_owned();
        let reader = timeout(Duration::from_secs(1), open_file_source(&fifo_source))
            .await
            .expect("opening a FIFO reader must not wait for a writer")
            .unwrap();
        drop(reader);

        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_path = path.to_string_lossy().to_string();
        let task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reopening_reader(
                &task_path,
                &mut *encoder,
                Arc::new(Broadcaster::new("fifo-cancel-test", 1000)),
                &mut pcm_buf,
                &mut enc_buf,
                "fifo-cancel-test",
                &state,
                None,
                false,
                10,
                task_cancel,
            )
            .await
        });

        tokio::task::yield_now().await;
        cancel.cancel();
        timeout(Duration::from_secs(1), task)
            .await
            .expect("cancellation must not wait for a FIFO writer")
            .unwrap()
            .unwrap();

        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fifo_reader_reopens_after_a_writer_disconnects() {
        // This catches losing FIFO recovery after switching to nonblocking
        // receivers: separate writers must publish frames across an EOF.
        use tokio::net::unix::pipe;

        let path =
            std::env::temp_dir().join(format!("sonium-fifo-reopen-{}", uuid::Uuid::new_v4()));
        create_fifo(&path);
        let first = vec![0x33; 16];
        let second = vec![0x44; 16];
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        state.register_stream(
            "fifo-reopen-test",
            None,
            "pcm",
            "800Hz/16bit/1ch",
            path.to_string_lossy(),
            1000,
            false,
            10,
            false,
            None,
            false,
        );
        let bc = Arc::new(Broadcaster::new("fifo-reopen-test", 1000));
        let mut audio = bc.subscribe();
        let mut events = state.events().subscribe();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_state = state.clone();
        let task_bc = bc.clone();
        let task_path = path.to_string_lossy().to_string();
        let task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reopening_reader(
                &task_path,
                &mut *encoder,
                task_bc,
                &mut pcm_buf,
                &mut enc_buf,
                "fifo-reopen-test",
                &task_state,
                None,
                false,
                10,
                task_cancel,
            )
            .await
        });

        let mut writer = timeout(Duration::from_secs(1), async {
            loop {
                match pipe::OpenOptions::new().open_sender(&path) {
                    Ok(writer) => break writer,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .expect("FIFO reader should open before the first writer");
        writer.write_all(&first).await.unwrap();
        drop(writer);
        let first_frame = timeout(Duration::from_secs(1), audio.recv())
            .await
            .expect("first FIFO writer should publish a frame")
            .unwrap();
        assert!(first_frame.wire_bytes.ends_with(&first));
        wait_for_stream_status(&mut events, StreamStatus::Playing).await;

        wait_for_stream_status(&mut events, StreamStatus::Recovering).await;
        let mut writer = timeout(Duration::from_secs(1), async {
            loop {
                match pipe::OpenOptions::new().open_sender(&path) {
                    Ok(writer) => break writer,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .expect("FIFO reader should reopen before the second writer");
        writer.write_all(&second).await.unwrap();
        drop(writer);
        let second_frame = timeout(Duration::from_secs(1), audio.recv())
            .await
            .expect("second FIFO writer should publish after reopening")
            .unwrap();
        assert!(second_frame.wire_bytes.ends_with(&second));
        wait_for_stream_status(&mut events, StreamStatus::Playing).await;

        cancel.cancel();
        timeout(Duration::from_secs(1), task)
            .await
            .expect("FIFO reader cancellation should finish")
            .unwrap()
            .unwrap();
        std::fs::remove_file(path).unwrap();
    }

    async fn wait_for_stream_status(
        events: &mut tokio::sync::broadcast::Receiver<Event>,
        expected: StreamStatus,
    ) {
        loop {
            match timeout(Duration::from_secs(1), events.recv())
                .await
                .expect("stream status transition should arrive")
                .unwrap()
            {
                Event::StreamStatus { status, .. } if status == expected => return,
                _ => continue,
            }
        }
    }

    #[test]
    fn file_fingerprint_keeps_creation_identity_when_available() {
        // This catches non-Unix fingerprints that only use size and mtime,
        // which can miss a same-sized replacement with preserved timestamps.
        let path =
            std::env::temp_dir().join(format!("sonium-fingerprint-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"fingerprint").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let fingerprint = FileFingerprint::from_metadata(&metadata);
        assert_eq!(fingerprint.created, metadata.created().ok());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn not_a_directory_source_is_terminal_error_not_recovery() {
        // This catches treating a malformed path as a transient missing producer.
        let parent = std::env::temp_dir().join(format!("sonium-notadir-{}", uuid::Uuid::new_v4()));
        std::fs::write(&parent, b"not a directory").unwrap();
        let source = parent.join("child");
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        state.register_stream(
            "notadir-test",
            None,
            "pcm",
            "800Hz/16bit/1ch",
            source.to_string_lossy(),
            1000,
            false,
            10,
            false,
            None,
            false,
        );
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_state = state.clone();
        let task_source = source.to_string_lossy().to_string();
        let mut task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reopening_reader(
                &task_source,
                &mut *encoder,
                Arc::new(Broadcaster::new("notadir-test", 1000)),
                &mut pcm_buf,
                &mut enc_buf,
                "notadir-test",
                &task_state,
                None,
                false,
                10,
                task_cancel,
            )
            .await
        });

        let completed = timeout(Duration::from_secs(1), &mut task).await;
        let result = match completed {
            Ok(result) => result.unwrap(),
            Err(_) => {
                cancel.cancel();
                task.await.unwrap()
            }
        };
        assert!(result.is_err(), "NotADirectory must not retry forever");
        let stream = state
            .all_streams()
            .into_iter()
            .find(|stream| stream.id == "notadir-test")
            .unwrap();
        assert_eq!(stream.status, StreamStatus::Error);
        assert_eq!(stream.recovery, None);

        std::fs::remove_file(parent).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_loop_source_is_terminal_error_not_recovery() {
        // This catches a permanent path configuration error that must not spin
        // forever under the same retry policy as a missing producer.
        use std::os::unix::fs::symlink;

        let source = std::env::temp_dir().join(format!("sonium-loop-{}", uuid::Uuid::new_v4()));
        symlink(&source, &source).unwrap();
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        state.register_stream(
            "loop-test",
            None,
            "pcm",
            "800Hz/16bit/1ch",
            source.to_string_lossy(),
            1000,
            false,
            10,
            false,
            None,
            false,
        );
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let task_state = state.clone();
        let task_source = source.to_string_lossy().to_string();
        let mut task = tokio::spawn(async move {
            let mut encoder =
                make_encoder("pcm", sonium_common::SampleFormat::new(800, 16, 1)).unwrap();
            let mut pcm_buf = vec![0u8; 16];
            let mut enc_buf = Vec::new();
            run_reopening_reader(
                &task_source,
                &mut *encoder,
                Arc::new(Broadcaster::new("loop-test", 1000)),
                &mut pcm_buf,
                &mut enc_buf,
                "loop-test",
                &task_state,
                None,
                false,
                10,
                task_cancel,
            )
            .await
        });

        let completed = timeout(Duration::from_secs(1), &mut task).await;
        let result = match completed {
            Ok(result) => result.unwrap(),
            Err(_) => {
                cancel.cancel();
                task.await.unwrap()
            }
        };
        assert!(result.is_err(), "symlink loops must not retry forever");
        let stream = state
            .all_streams()
            .into_iter()
            .find(|stream| stream.id == "loop-test")
            .unwrap();
        assert_eq!(stream.status, StreamStatus::Error);
        assert_eq!(stream.recovery, None);

        std::fs::remove_file(source).unwrap();
    }

    fn test_source(id: &str, source: String) -> StreamSource {
        let mut stream = ServerConfig::default().streams.remove(0);
        stream.id = id.into();
        stream.source = source;
        stream.codec = "pcm".into();
        stream.sample_format = sonium_common::SampleFormat::new(8_000, 16, 1);
        stream.chunk_ms = Some(10);
        stream
    }

    fn start(
        stream: StreamSource,
    ) -> (
        broadcast::Receiver<crate::broadcaster::AudioFrame>,
        Arc<ServerState>,
        CancellationToken,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let bc = Arc::new(Broadcaster::new(&stream.id, 200));
        let audio = bc.subscribe();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(
            bc,
            stream,
            state.clone(),
            crate::broadcaster::new_registry(),
            cancel.clone(),
        ));
        (audio, state, cancel, task)
    }

    /// The sender may start after Sonium, and may be restarted at any time.
    #[tokio::test]
    async fn tcp_connect_source_retries_until_the_sender_is_back() {
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = reserved.local_addr().unwrap();
        drop(reserved);
        let (mut audio, _state, cancel, task) = start(test_source("tcp", format!("tcp://{addr}")));
        tokio::time::sleep(Duration::from_millis(100)).await;

        for _ in 0..2 {
            let listener = TcpListener::bind(addr).await.unwrap();
            let (mut sender, _) = timeout(Duration::from_secs(3), listener.accept())
                .await
                .expect("the source did not reconnect")
                .unwrap();
            sender.write_all(&[1; 160]).await.unwrap();
            timeout(Duration::from_secs(1), audio.recv())
                .await
                .expect("no audio after connecting")
                .unwrap();
        }

        cancel.cancel();
        timeout(Duration::from_secs(1), task)
            .await
            .expect("cancelling must stop the retries")
            .unwrap()
            .unwrap();
    }

    /// ffmpeg, librespot and others log to stderr for as long as they run.
    #[cfg(unix)]
    #[tokio::test]
    async fn pipe_source_survives_a_child_that_logs_a_lot() {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!("sonium-noisy-{}", uuid::Uuid::new_v4()));
        // Log far more than any pipe buffer holds, then produce one frame.
        std::fs::write(
            &script,
            "#!/bin/sh\nhead -c 300000 /dev/zero >&2 || exit 9\nhead -c 160 /dev/zero\nsleep 5\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (mut audio, _state, _cancel, task) =
            start(test_source("noisy", format!("pipe://{}", script.display())));
        let frame = timeout(Duration::from_millis(1_500), audio.recv()).await;
        task.abort();
        let _ = std::fs::remove_file(&script);
        frame.expect("the child died or blocked").unwrap();
    }

    /// Falling back to a source with another codec must reach the decoders.
    #[tokio::test]
    async fn meta_failover_announces_the_codec_of_the_new_source() {
        let registry = crate::broadcaster::new_registry();
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let primary = Arc::new(Broadcaster::new("primary", 200));
        primary.set_codec_header(Bytes::from_static(b"opus"));
        let backup = Arc::new(Broadcaster::new("backup", 200));
        backup.set_codec_header(Bytes::from_static(b"flac"));
        for bc in [&primary, &backup] {
            crate::broadcaster::register(&registry, bc.clone());
        }
        let meta = Arc::new(Broadcaster::new("meta", 200));
        let mut events = state.events().subscribe();
        let task = tokio::spawn(run_meta(
            test_source("meta", "meta://primary/backup".into()),
            meta.clone(),
            state.clone(),
            registry,
        ));
        while backup.receiver_count() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(meta.codec_header().unwrap(), "opus");

        backup.publish(Bytes::from_static(b"frame"));
        timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(Event::StreamRestarted { stream_id }) = events.recv().await {
                    assert_eq!(stream_id, "meta");
                    break;
                }
            }
        })
        .await
        .expect("sessions were not told to fetch the new header");
        assert_eq!(meta.codec_header().unwrap(), "flac");
        task.abort();
    }

    /// Whoever listens to a meta stream sees the song of the source on air.
    #[tokio::test]
    async fn meta_stream_shows_the_metadata_of_its_active_source() {
        let registry = crate::broadcaster::new_registry();
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let song = |title: &str| sonium_control::metadata::StreamMetadata {
            title: Some(title.into()),
            artist: None,
            album: None,
            artwork_url: None,
            duration_ms: None,
            position_ms: None,
            position_updated_at: None,
        };
        let mut sources = Vec::new();
        for id in ["spotify", "radio", "meta"] {
            state.register_stream(id, None, "pcm", "", "-", 200, false, 10, false, None, false);
            let bc = Arc::new(Broadcaster::new(id, 200));
            bc.set_codec_header(Bytes::from_static(b"pcm"));
            crate::broadcaster::register(&registry, bc.clone());
            sources.push(bc);
        }
        state.set_stream_metadata("spotify", Some(song("So What")));
        state.set_stream_metadata("radio", Some(song("News")));

        let mut events = state.events().subscribe();
        let task = tokio::spawn(run_meta(
            test_source("meta", "meta://spotify/radio".into()),
            sources[2].clone(),
            state.clone(),
            registry,
        ));
        while sources[1].receiver_count() == 0 {
            tokio::task::yield_now().await;
        }
        let mut next_title = async || {
            timeout(Duration::from_secs(1), async {
                loop {
                    if let Ok(Event::StreamMetadata {
                        stream_id,
                        metadata,
                    }) = events.recv().await
                    {
                        if stream_id == "meta" {
                            return metadata.and_then(|m| m.title);
                        }
                    }
                }
            })
            .await
            .expect("the meta stream did not change its metadata")
        };

        sources[1].publish(Bytes::from_static(b"frame"));
        assert_eq!(next_title().await.as_deref(), Some("News"));
        state.set_stream_metadata("radio", Some(song("Weather")));
        assert_eq!(next_title().await.as_deref(), Some("Weather"));
        sources[0].publish(Bytes::from_static(b"frame"));
        assert_eq!(next_title().await.as_deref(), Some("So What"));
        task.abort();
    }

    async fn next_status(
        events: &mut tokio::sync::broadcast::Receiver<Event>,
        id: &str,
    ) -> StreamStatus {
        timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await {
                    Ok(Event::StreamStatus {
                        stream_id, status, ..
                    }) if stream_id == id => return status,
                    Ok(_) => {}
                    Err(e) => panic!("event bus: {e}"),
                }
            }
        })
        .await
        .expect("no status change")
    }

    /// `silence_on_idle` keeps a source sending, which must not hold on to a
    /// meta stream while another source has something to play.
    #[tokio::test]
    async fn meta_prefers_a_playing_source_over_the_silence_of_an_idle_one() {
        let registry = crate::broadcaster::new_registry();
        let state = Arc::new(ServerState::new(
            Arc::new(sonium_control::EventBus::new()),
            None,
            vec![],
            vec![],
        ));
        let mut sources = Vec::new();
        for id in ["spotify", "radio", "meta"] {
            state.register_stream(id, None, "pcm", "", "-", 200, false, 10, false, None, false);
            let bc = Arc::new(Broadcaster::new(id, 200));
            bc.set_codec_header(Bytes::from_static(b"pcm"));
            crate::broadcaster::register(&registry, bc.clone());
            sources.push(bc);
        }
        let mut stream = test_source("meta", "meta://spotify/radio".into());
        stream.idle_timeout_ms = Some(300);
        let mut audio = sources[2].subscribe();
        let mut events = state.events().subscribe();
        let task = tokio::spawn(run_meta(
            stream,
            sources[2].clone(),
            state.clone(),
            registry,
        ));
        while sources[1].receiver_count() == 0 {
            tokio::task::yield_now().await;
        }
        state.set_stream_status("radio", StreamStatus::Playing);
        sources[0].publish(Bytes::from_static(b"silence"));
        assert_eq!(audio.recv().await.unwrap().wire_bytes, "silence");
        sources[1].publish(Bytes::from_static(b"news"));
        assert_eq!(audio.recv().await.unwrap().wire_bytes, "news");
        assert_eq!(
            next_status(&mut events, "meta").await,
            StreamStatus::Playing
        );

        // Nothing at all arrives any more.
        assert_eq!(next_status(&mut events, "meta").await, StreamStatus::Idle);
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pipe_source_starts_once_its_command_exists() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sonium-late-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("source");
        let (mut audio, state, _cancel, task) =
            start(test_source("late", format!("pipe://{}", script.display())));
        state.register_stream(
            "late", None, "pcm", "", "-", 200, false, 10, false, None, false,
        );
        timeout(Duration::from_secs(1), async {
            while state.stream_status("late") != Some(StreamStatus::Recovering) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the missing command was not reported");

        let staged = dir.join("staged");
        std::fs::write(&staged, "#!/bin/sh\nhead -c 160 /dev/zero\nsleep 5\n").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&staged, &script).unwrap();
        let frame = timeout(Duration::from_secs(4), audio.recv()).await;
        task.abort();
        let _ = std::fs::remove_dir_all(&dir);
        frame.expect("the command was not retried").unwrap();
    }

    #[tokio::test]
    async fn accepting_survives_transient_errors() {
        let mut attempts = 0;
        let accepted = accept_retrying("test", || {
            attempts += 1;
            let result = if attempts < 4 {
                Err(io::Error::from_raw_os_error(24)) // EMFILE
            } else {
                Ok("client")
            };
            std::future::ready(result)
        })
        .await;
        assert_eq!(accepted, "client");
    }

    /// The output of a program closes a moment before the program counts as
    /// finished. The reason of its death must not get lost in between.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_dies_leaves_its_reason() {
        for delay in ["0", "0.1"] {
            let state = Arc::new(ServerState::new(
                Arc::new(sonium_control::EventBus::new()),
                None,
                vec![],
                vec![],
            ));
            let stream = StreamSource {
                id: "radio".into(),
                source: format!(
                    "pipe:///bin/sh?-c&exec >%26-; sleep {delay}; echo no such station >%262; exit 3"
                ),
                codec: "pcm".into(),
                ..Default::default()
            };
            let reader = run(
                Arc::new(Broadcaster::new("radio", 1000)),
                stream,
                state.clone(),
                crate::broadcaster::new_registry(),
                CancellationToken::new(),
            );
            let noted = async {
                while state.source_errors("radio", None).is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                _ = reader => panic!("the source gave up"),
                result = timeout(Duration::from_millis(1500), noted) => {
                    assert!(result.is_ok(), "no reason after {delay} s");
                }
            }
            assert_eq!(
                state.source_errors("radio", None),
                ["/bin/sh: no such station"]
            );
        }
    }
}
