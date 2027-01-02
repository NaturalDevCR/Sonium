use socket2::{SockRef, TcpKeepalive};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use sonium_transport::arq::{decode_time_echo, encode_time_probe};
use sonium_transport::{ArqReceiver, RtpPacket, RTP_CLOCK_RATE};
use std::sync::atomic::{AtomicU64, Ordering};

use sonium_common::config::{ClientConfig, MAX_CLIENT_ID_LEN};
use sonium_protocol::{
    header::{validate_payload_size, HEADER_SIZE},
    messages::{EqBand, HealthReport, Hello, Message, TimeMsg},
    MessageHeader, MessageType,
};
use sonium_sync::time_provider::now_us;
use sonium_sync::{PcmChunk, SyncBuffer, TimeProvider};

use crate::decoder::ActiveDecoder;
use crate::ducking::{DuckEnvelope, DuckGain};
use crate::eq::SmoothedEqProcessor;
use crate::player::Player;

use tokio::sync::mpsc;

enum IncomingFrame {
    Message(MessageHeader, Vec<u8>),
    Closed(String),
}

enum UdpMediaEvent {
    Packet {
        sequence: u16,
        timestamp: u32,
        payload: Vec<u8>,
    },
    DecodeError,
}

const MAX_CONCEALMENT_PACKETS_PER_GAP: u16 = 10;

const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// Upper bounds for server-provided timing values (defensive clamps).
const MAX_BUFFER_MS: i32 = 60_000;
const MAX_LATENCY_MS: i32 = 10_000;

/// Delay (ms) between a chunk's server timestamp and its playout.
///
/// Same semantics as Snapcast: the stream buffer minus the per-client
/// latency offsets. A positive latency makes this client play *earlier*, which
/// compensates for extra output delay after the DAC (Bluetooth speakers, AV
/// receivers, TVs). Adding the latency instead would push such a speaker even
/// further behind the rest of the group.
fn playout_delay_ms(server_buffer_ms: i32, client_latency_ms: i32, server_latency_ms: i32) -> i64 {
    (i64::from(server_buffer_ms) - i64::from(client_latency_ms) - i64::from(server_latency_ms))
        .max(0)
}
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_QUEUE_CAPACITY: usize = 64;

/// Derive a stable protocol-safe ID from an arbitrary local hostname.
fn client_id_from_hostname(hostname: &str, instance: u32) -> String {
    let mut normalized = String::with_capacity(hostname.len());
    for byte in hostname.bytes() {
        if byte.is_ascii_alphanumeric() {
            normalized.push((byte as char).to_ascii_lowercase());
        } else if !normalized.ends_with('-') {
            normalized.push('-');
        }
    }
    let normalized = normalized.trim_matches('-');
    let normalized = if normalized.is_empty() {
        "sonium-client"
    } else {
        normalized
    };
    let instance_suffix = format!("-{instance}");
    if normalized.len() + instance_suffix.len() <= MAX_CLIENT_ID_LEN {
        return format!("{normalized}{instance_suffix}");
    }

    let disambiguator = format!("-{:08x}", stable_hostname_hash(hostname));
    let prefix_len = MAX_CLIENT_ID_LEN - disambiguator.len() - instance_suffix.len();
    let prefix = normalized[..prefix_len].trim_end_matches('-');
    format!("{prefix}{disambiguator}{instance_suffix}")
}

fn stable_hostname_hash(hostname: &str) -> u32 {
    hostname.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// Dedicated TCP writer task — owns the write half exclusively so the
/// main select! loop never blocks on a TCP write.  Control messages
/// (time-sync requests, health reports, announcement ACKs) arrive via a
/// bounded channel and are written to the socket sequentially.
async fn tcp_writer_task(mut writer: OwnedWriteHalf, mut ctrl_rx: mpsc::Receiver<Vec<u8>>) {
    loop {
        let Some(buf) = ctrl_rx.recv().await else {
            break;
        };
        if let Err(e) = write_all_with_timeout(&mut writer, &buf).await {
            warn!("Client writer task error: {e}");
            break;
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub enum ConnectionStatus {
    Connecting,
    Connected,
    Ready,
    Disconnected,
    Error(String),
}

/// Main client loop — connects, syncs clock, decodes and plays audio.
/// Auto-reconnects on disconnect with exponential backoff.
pub async fn run(
    server_addr: String,
    cfg: ClientConfig,
    health_tx: Option<mpsc::UnboundedSender<HealthReport>>,
    on_server: bool,
) -> anyhow::Result<()> {
    run_with_status(server_addr, cfg, health_tx, None, on_server).await
}

pub async fn run_with_status(
    server_addr: String,
    cfg: ClientConfig,
    health_tx: Option<mpsc::UnboundedSender<HealthReport>>,
    status_tx: Option<mpsc::UnboundedSender<ConnectionStatus>>,
    on_server: bool,
) -> anyhow::Result<()> {
    let mut backoff = Duration::from_millis(500);

    loop {
        let _ = status_tx
            .as_ref()
            .map(|tx| tx.send(ConnectionStatus::Connecting));

        match connect_and_run(
            &server_addr,
            &cfg,
            health_tx.clone(),
            status_tx.clone(),
            &mut backoff,
            on_server,
        )
        .await
        {
            Ok(()) => {
                let _ = status_tx
                    .as_ref()
                    .map(|tx| tx.send(ConnectionStatus::Disconnected));
                info!("Disconnected cleanly");
                backoff = Duration::from_millis(500);
            }
            Err(e) => {
                let _ = status_tx
                    .as_ref()
                    .map(|tx| tx.send(ConnectionStatus::Error(e.to_string())));
                warn!(
                    "Disconnected with error: {e} — reconnecting in {}ms",
                    backoff.as_millis()
                );
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn connect_and_run(
    addr: &str,
    cfg: &ClientConfig,
    health_tx: Option<mpsc::UnboundedSender<HealthReport>>,
    status_tx: Option<mpsc::UnboundedSender<ConnectionStatus>>,
    backoff: &mut Duration,
    on_server: bool,
) -> anyhow::Result<()> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    configure_tcp_stream(&stream);
    let server_ip = stream.peer_addr()?.ip();
    *backoff = Duration::from_millis(500);
    let (reader, mut writer) = stream.into_split();
    let _ = status_tx
        .as_ref()
        .map(|tx| tx.send(ConnectionStatus::Connected));
    info!(%addr, "Connected to server (TCP_NODELAY=true)");

    let mut time_provider = TimeProvider::new();
    time_provider.set_on_server(on_server);

    // Bind a local UDP socket for RTP media reception.
    // Port 0 lets the OS assign an ephemeral port; we advertise it in Hello.
    let udp_socket = Arc::new(UdpSocket::bind("0.0.0.0:0").await?);
    let udp_port = udp_socket.local_addr()?.port();
    debug!(udp_port, "UDP media socket bound");

    // 1. Send Hello (direct write, before the writer task takes ownership)
    let hostname = hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "sonium-client".into());
    let display_name = cfg.client_name.as_deref().unwrap_or(&hostname);
    let client_id = client_id_from_hostname(&hostname, cfg.instance);

    let mut hello_msg = Hello::new(display_name, &client_id);
    hello_msg.hostname = display_name.to_owned();
    hello_msg.udp_port = udp_port;
    let hello = Message::Hello(hello_msg);
    write_all_with_timeout(&mut writer, &hello.encode()).await?;
    info!(udp_port, "Hello sent");

    // Channel and writer task: all subsequent writes go through the channel
    // so the main select! loop never blocks on TCP backpressure.
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(CONTROL_QUEUE_CAPACITY);
    let writer_task = tokio::spawn(tcp_writer_task(writer, ctrl_rx));
    let mut announcement_acks = AnnouncementAckQueue::new(ctrl_tx.clone());

    // 2. Wait for CodecHeader, then ServerSettings
    let mut decoder: Option<ActiveDecoder> = None;
    let mut player: Option<Player> = None;
    let mut sync_buf: Option<SyncBuffer> = None;
    let mut playback_handle: Option<crate::player::PlaybackHandle> = None;
    let mut playback_offset: Option<std::sync::Arc<std::sync::atomic::AtomicI64>> = None;
    let duck_gain = DuckGain::default();
    let mut duck_envelope = DuckEnvelope::new(duck_gain.clone());
    let mut volume: u8 = 100;
    let mut muted = false;
    let mut soft_volume = SoftVolume::default();
    let mut eq_bands: Vec<EqBand> = vec![];
    let mut eq_enabled = false;
    let mut eq_processor: Option<SmoothedEqProcessor> = None;
    let mut server_buffer_ms: i32 = 500; // Default buffer depth until ServerSettings arrives
    let mut server_latency_ms: i32 = 0;
    // Last group target broadcast by the server, used to compute sync_error_to_group_us.
    let mut last_group_target_us: Option<i64> = None;

    let mut pending_time: Option<(u16, i64)> = None; // (msg_id, sent_us)

    // Channel for WireChunk payload bytes received via UDP RTP path.
    let mut udp_chunk_rx: Option<tokio_mpsc::UnboundedReceiver<UdpMediaEvent>> = None;
    let mut udp_recv_task: Option<tokio::task::JoinHandle<()>> = None;
    // Channel for UDP time-probe echo results (t_sent_us, t_recv_us, t_server_recv_us).
    let mut udp_time_rx: Option<tokio_mpsc::UnboundedReceiver<(i64, i64, i64)>> = None;
    let mut udp_time_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut rtp_packets_received = 0u32;
    let mut rtp_sequence_gaps = 0u32;
    let mut rtp_decode_error_count = 0u32;
    let mut rtp_concealed_packets = 0u32;
    let mut last_rtp_sequence: Option<u16> = None;
    let mut last_rtp_timestamp: Option<u32> = None;

    // ARQ metrics (shared with the ARQ receiver task via atomics).
    let arq_nacks_sent = Arc::new(AtomicU64::new(0));
    let arq_retransmit_received = Arc::new(AtomicU64::new(0));
    let arq_fec_recovered = Arc::new(AtomicU64::new(0));

    // Start periodic tasks
    let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
    let read_task = tokio::spawn(socket_reader(reader, incoming_tx));
    let mut audio_tick = tokio::time::interval(tokio::time::Duration::from_millis(5));
    let mut quick_sync_remaining = 50u8;
    let mut sync_tick = tokio::time::interval(tokio::time::Duration::from_millis(100));
    let mut health_tick = tokio::time::interval(tokio::time::Duration::from_secs(2));
    let mut sync_seq: u16 = 0;
    queue_time_request(&ctrl_tx, &mut sync_seq, &mut pending_time);

    let result = loop {
        tokio::select! {
            // Audio pump: drain every chunk that is ready from SyncBuffer into the
            // Player ring buffer.  We no longer gate on target depth — Snapcast-style
            // behaviour: if a chunk is due, play it.  The Player ring buffer absorbs
            // jitter; underruns are handled by the CPAL callback fade-to-silence.
            _ = audio_tick.tick() => {
                let now_server_ms = time_provider.to_server_time(now_us()) / 1_000;
                if !announcement_acks.send(duck_envelope.tick(now_server_ms)) {
                    warn!("Control queue saturated — disconnecting before announcement ACKs can grow unbounded");
                    break Ok(());
                }
                if playback_handle.is_some() {
                    continue;
                }
                if time_provider.sample_count() == 0 {
                    continue;
                }
                if let (Some(pl), Some(buf)) = (player.as_mut(), sync_buf.as_mut()) {
                    let now_server = time_provider.to_server_time(now_us());
                    while let Some(chunk) = buf.pop_ready(now_server) {
                        if let Err(e) = pl.write(&chunk.samples) {
                            warn!("Audio pump write error: {e}");
                            break;
                        }
                    }
                }
            }

            // Sync clock with server
            _ = sync_tick.tick() => {
                let is_quick = quick_sync_remaining > 0 || time_provider.sample_count() < 50;
                if is_quick {
                    quick_sync_remaining = quick_sync_remaining.saturating_sub(1);
                } else if sync_tick.period().as_millis() == 100 {
                    sync_tick = tokio::time::interval(tokio::time::Duration::from_secs(1));
                    sync_tick.tick().await;
                }

                queue_time_request(&ctrl_tx, &mut sync_seq, &mut pending_time);
            }

            // Health report
            _ = health_tick.tick() => {
                let now_server = time_provider.to_server_time(now_us());
                let report_msg = if let Some(buf) = sync_buf.as_mut() {
                    let player_health = player.as_ref().map(|p| p.take_health()).unwrap_or_default();

                    // When the experimental callback path is active, audio lives in
                    // PlaybackTimeline (playback_handle), not in the legacy SyncBuffer.
                    // Pull metrics from the right source so the server sees real data.
                    let (jitter, buffer_depth_ms, stale_drops, underruns, buf_len, drift_drops, drift_dups) =
                        if let Some(playback) = playback_handle.as_ref() {
                            let rep = playback.get_report(now_server);
                            (
                                (playback.jitter_us() / 1000) as u32,
                                rep.buffer_depth_ms,
                                rep.stale_drop_count,
                                rep.underrun_count,
                                playback.len() as u32,
                                player_health.drift_drop_count + buf.take_drift_drop_count(),
                                player_health.drift_dup_count + buf.take_drift_dup_count(),
                            )
                        } else {
                            let report = buf.get_report(now_server);
                            (
                                (buf.jitter_us() / 1000) as u32,
                                report.buffer_depth_ms,
                                report.stale_drop_count,
                                report.underrun_count + player_health.underrun_count,
                                buf.len() as u32,
                                player_health.drift_drop_count + buf.take_drift_drop_count(),
                                player_health.drift_dup_count + buf.take_drift_dup_count(),
                            )
                        };

                    let output_buffer_ms = player
                        .as_ref()
                        .map(|p| (p.buffered_us().max(0) / 1000) as u32)
                        .unwrap_or(0);
                    let target_playout_latency_ms =
                        playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) as u32;

                    // Pull playout-error percentiles from whichever buffer is active.
                    let (playout_p50, playout_p95, playout_p99) =
                        if let Some(playback) = playback_handle.as_ref() {
                            playback.playout_error_percentiles_us()
                        } else {
                            buf.playout_error_percentiles_us()
                        };

                    let clock_offset_us = time_provider.offset_us();
                    let total_offset_us = time_provider.total_offset_us();
                    let group_offset_applied_us = total_offset_us - clock_offset_us;
                    let sync_error_to_group_us = match last_group_target_us {
                        Some(target) => total_offset_us - target,
                        None => 0,
                    };

                    sonium_protocol::messages::HealthReport::new(
                        underruns,
                        player_health.overrun_count,
                        stale_drops,
                        buffer_depth_ms,
                        jitter,
                        (clock_offset_us / 1000) as i32,
                    )
                    .with_queue_metrics(output_buffer_ms, buf_len, target_playout_latency_ms)
                    .with_callback_metrics(
                        player_health.callback_starvation_count,
                        player_health.audio_callback_xrun_count,
                    )
                    .with_rtp_metrics(
                        rtp_packets_received,
                        rtp_sequence_gaps,
                        rtp_decode_error_count,
                        rtp_concealed_packets,
                    )
                    .with_arq_metrics(
                        arq_nacks_sent.load(Ordering::Relaxed) as u32,
                        arq_retransmit_received.load(Ordering::Relaxed) as u32,
                        arq_fec_recovered.load(Ordering::Relaxed) as u32,
                    )
                    .with_drift_metrics(drift_drops, drift_dups)
                    .with_sync_metrics(
                        clock_offset_us,
                        group_offset_applied_us,
                        total_offset_us,
                        sync_error_to_group_us,
                    )
                    .with_playout_error(
                        playout_p50,
                        playout_p95,
                        playout_p99,
                        player_health.callback_duration_p99_us,
                        player_health.output_latency_us,
                    )
                } else {
                    // Send idle report to keep status "Connected"
                    sonium_protocol::messages::HealthReport::new(
                        0, 0, 0, 0, 0,
                        (time_provider.offset_us() / 1000) as i32,
                    )
                };

                if let Some(tx) = health_tx.as_ref() {
                    let _ = tx.send(report_msg.clone());
                }

                let msg = Message::HealthReport(report_msg).encode();
                if ctrl_tx.try_send(msg).is_err() {
                    warn!("Control queue saturated — disconnecting slow server connection");
                    break Ok(());
                }
            }

            // Read next message from server
            incoming = incoming_rx.recv() => {
                let Some(incoming) = incoming else {
                    warn!("Connection reader stopped");
                    break Ok(());
                };
                let (hdr, payload) = match incoming {
                    IncomingFrame::Message(hdr, payload) => (hdr, payload),
                    IncomingFrame::Closed(reason) => {
                        warn!("Connection closed or read error: {reason}");
                        break Ok(());
                    }
                };

                match hdr.msg_type {
                    MessageType::CodecHeader => {
                        let ch = sonium_protocol::messages::CodecHeader::decode(&payload)?;
                        info!(codec = %ch.codec, "CodecHeader received");
                        let dec = ActiveDecoder::from_codec(&ch.codec, &ch.header_data)?;
                        let fmt = dec.sample_format();

                        let offset_us = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(time_provider.offset_us()));
                        let playback = if cfg.experimental_callback {
                            Some(crate::player::PlaybackHandle::new(fmt, offset_us.clone()))
                        } else {
                            None
                        };

                        // Close the old output first: a device without software mixing
                        // can only be opened once.
                        drop(player.take());
                        let p   = Player::new(fmt, cfg.device.as_deref(), playback.clone(), duck_gain.clone())?;
                        let mut buf = SyncBuffer::new(fmt);
                        let target_buffer_ms =
                            playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) as i32;
                        buf.set_target_buffer_ms(target_buffer_ms);
                        if let Some(playback) = playback.as_ref() {
                            playback.set_target_buffer_ms(target_buffer_ms);
                        }
                        eq_processor = Some(SmoothedEqProcessor::new(eq_enabled, &eq_bands, fmt.rate, fmt.channels as usize));
                        decoder  = Some(dec);
                        player   = Some(p);
                        sync_buf = Some(buf);
                        playback_handle = playback;
                        playback_offset = Some(offset_us);
                        let _ = status_tx
                            .as_ref()
                            .map(|tx| tx.send(ConnectionStatus::Ready));
                    }

                    MessageType::ServerSettings => {
                        let ss = sonium_protocol::messages::ServerSettings::decode(&payload)?;
                        volume   = ss.volume.min(100);
                        muted    = ss.muted;
                        eq_bands = ss.eq_bands;
                        eq_enabled = ss.eq_enabled;
                        // Clamp network-provided values before doing arithmetic on them.
                        server_buffer_ms = ss.buffer_ms.clamp(0, MAX_BUFFER_MS);
                        server_latency_ms = ss.latency.clamp(-MAX_LATENCY_MS, MAX_LATENCY_MS);
                        let target_buffer_ms =
                            playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) as i32;
                        info!(server_buffer_ms, client_latency_ms = cfg.latency_ms, server_latency_ms, target_buffer_ms, "ServerSettings applied — buffer target");
                        if let Some(buf) = sync_buf.as_mut() {
                            buf.set_target_buffer_ms(target_buffer_ms);
                        }
                        if let Some(playback) = playback_handle.as_ref() {
                            playback.set_target_buffer_ms(target_buffer_ms);
                        }
                        if server_buffer_ms <= 50 {
                            time_provider.set_window_size(50);
                        } else {
                            time_provider.set_window_size(200);
                        }
                        if let Some(pl) = player.as_mut() {
                            pl.set_buffer_limit_ms(target_buffer_ms.max(80));
                        }
                        if let Some(dec) = decoder.as_ref() {
                            let fmt = dec.sample_format();
                            if let Some(eq) = eq_processor.as_mut() {
                                eq.set_config(eq_enabled, &eq_bands);
                            } else {
                                eq_processor = Some(SmoothedEqProcessor::new(
                                    eq_enabled,
                                    &eq_bands,
                                    fmt.rate,
                                    fmt.channels as usize,
                                ));
                            }
                        }
                        debug!(volume = ss.volume, muted = ss.muted, buffer_ms = ss.buffer_ms, latency_ms = ss.latency, "ServerSettings applied");

                        if (ss.transport_mode == "rtp_udp" || ss.transport_mode == "rist") && udp_chunk_rx.is_none() {
                            let (udp_tx, udp_rx) = tokio_mpsc::unbounded_channel::<UdpMediaEvent>();
                            udp_chunk_rx = Some(udp_rx);
                            let sock = udp_socket.clone();
                            let is_arq = ss.transport_mode == "rist";
                            // Server UDP address: same IP as TCP peer, port from ServerSettings.
                            let server_udp_addr = std::net::SocketAddr::new(
                                server_ip,
                                ss.server_udp_port,
                            );
                            let arq_nacks = arq_nacks_sent.clone();
                            let arq_retx = arq_retransmit_received.clone();
                            let arq_fec = arq_fec_recovered.clone();

                            // Spawn UDP time-probe task for low-jitter clock sync.
                            // Uses a separate socket so it doesn't mix with audio traffic.
                            {
                                let (time_tx, time_rx) = tokio_mpsc::unbounded_channel();
                                udp_time_rx = Some(time_rx);
                                let probe_addr = server_udp_addr;
                                udp_time_task = Some(tokio::spawn(udp_time_probe_loop(probe_addr, time_tx)));
                                info!(%server_udp_addr, "UDP time-probe task started");
                            }

                            udp_recv_task = Some(tokio::spawn(async move {
                                if is_arq {
                                    // ARQ mode: use ArqReceiver for reliable delivery with
                                    // NACK-based retransmission and FEC recovery.
                                    let mut arq = ArqReceiver::new(sock.clone(), server_udp_addr, 0);
                                    loop {
                                        match arq.recv_audio().await {
                                            Ok(Some(frame)) => {
                                                // Report ARQ metrics periodically.
                                                arq_nacks.store(arq.nacks_sent(), Ordering::Relaxed);
                                                arq_retx.store(arq.retransmit_received(), Ordering::Relaxed);
                                                arq_fec.store(arq.fec_recovered(), Ordering::Relaxed);

                                                if udp_tx
                                                    .send(UdpMediaEvent::Packet {
                                                        sequence: frame.sequence,
                                                        timestamp: frame.timestamp,
                                                        payload: frame.payload,
                                                    })
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Ok(None) => break,
                                            Err(e) => {
                                                debug!("ARQ receiver error: {e}");
                                                if udp_tx.send(UdpMediaEvent::DecodeError).is_err() {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    // Plain RTP/UDP mode: no reliability layer.
                                    let mut buf = vec![0u8; 65_535];
                                    loop {
                                        match sock.recv(&mut buf).await {
                                            Ok(n) => {
                                                match RtpPacket::decode(&buf[..n]) {
                                                    Ok(pkt) => {
                                                        if udp_tx
                                                            .send(UdpMediaEvent::Packet {
                                                                sequence: pkt.sequence,
                                                                timestamp: pkt.timestamp,
                                                                payload: pkt.payload,
                                                            })
                                                            .is_err()
                                                        {
                                                            break;
                                                        }
                                                    }
                                                    Err(e) => {
                                                        debug!("RTP decode error: {e}");
                                                        if udp_tx.send(UdpMediaEvent::DecodeError).is_err() {
                                                            break;
                                                        }
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                warn!("UDP receiver error: {e}");
                                                break;
                                            }
                                        }
                                    }
                                }
                            }));
                            info!(transport = %ss.transport_mode, "UDP media receiver started");
                        } else if ss.transport_mode == "tcp" && udp_chunk_rx.is_some() {
                            // Switching from any UDP-based transport back to TCP.
                            udp_chunk_rx = None;
                            udp_time_rx = None;
                            if let Some(task) = udp_recv_task.take() {
                                task.abort();
                            }
                            if let Some(task) = udp_time_task.take() {
                                task.abort();
                            }
                            last_rtp_sequence = None;
                            last_rtp_timestamp = None;
                            info!(transport = %ss.transport_mode, "UDP media receiver stopped");
                        }
                    }

                    MessageType::WireChunk => {
                        let chunk = sonium_protocol::messages::WireChunk::decode(&payload)?;
                        if let (Some(dec), Some(_pl), Some(_buf)) =
                            (decoder.as_mut(), player.as_mut(), sync_buf.as_mut())
                        {
                            let mut samples = Vec::new();
                            if let Err(e) = dec.decode(&chunk.data, &mut samples) {
                                // One corrupt frame must not tear down the whole session.
                                warn!("Dropping undecodable audio chunk: {e}");
                                samples.clear();
                            }
                            let channels = dec.sample_format().channels as usize;
                            soft_volume.apply(&mut samples, channels, volume, muted);
                            if let Some(ref mut eq) = eq_processor {
                                eq.apply(&mut samples);
                            }

                            // Calculate absolute playout time in server clock
                            let playout_us = chunk.timestamp.to_micros()
                                + playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) * 1000;

                            let now_server = time_provider.to_server_time(now_us());
                            if !samples.is_empty() {
                                let pcm_chunk = PcmChunk::new(playout_us, samples, dec.sample_format());
                                if let Some(playback) = playback_handle.as_ref() {
                                    playback.push(pcm_chunk, now_server);
                                } else if let Some(buf) = sync_buf.as_mut() {
                                    buf.push(pcm_chunk, now_server);
                                }
                            }
                        }
                    }

                    MessageType::AnnouncementControl => {
                        let control = sonium_protocol::messages::AnnouncementControlV1::decode(&payload)?;
                        let now_server_ms = time_provider.to_server_time(now_us()) / 1_000;
                        let acknowledgements =
                            duck_envelope.handle_control(control, now_server_ms);
                        if !announcement_acks.send(acknowledgements) {
                            warn!("Control queue saturated — disconnecting before announcement ACKs can grow unbounded");
                            break Ok(());
                        }
                    }

                    MessageType::Time => {
                        if let Some((expected_id, sent_us)) = pending_time.take() {
                            if hdr.refers_to == expected_id {
                                let recv_us = now_us();
                                let rtt_us = recv_us - sent_us;
                                let time_msg = TimeMsg::decode(&payload)?;
                                let server_lat_us = time_msg.latency.to_micros();
                                time_provider.update(sent_us, recv_us, server_lat_us);
                                if let Some(offset) = playback_offset.as_ref() {
                                    offset.store(time_provider.total_offset_us(), std::sync::atomic::Ordering::Relaxed);
                                }
                                let offset_ms = time_provider.offset_us() / 1000;
                                let rtt_ms = rtt_us / 1000;
                                let server_lat_ms = server_lat_us / 1000;
                                if rtt_ms > 50 || offset_ms.abs() > 200 {
                                    warn!(
                                        rtt_ms,
                                        server_lat_ms,
                                        offset_ms,
                                        "POOR clock sync — high RTT or large offset"
                                    );
                                } else {
                                    debug!(rtt_ms, server_lat_ms, offset_ms, "Clock sync updated");
                                }
                            }
                        }
                    }

                    MessageType::GroupSync => {
                        // Telemetry only. Older servers broadcast the median of all
                        // clients' clock offsets and asked each client to converge its
                        // own offset towards it. That is incorrect: every client needs
                        // its *own* server-local offset, so pulling it towards a group
                        // median re-introduces exactly the clock differences NTP-style
                        // sync removed (up to +/-50 ms). The measured offset is used as-is.
                        if let Ok(Message::GroupSync(gs)) = Message::from_payload(&hdr, &payload) {
                            last_group_target_us = Some(gs.group_offset_us);
                        }
                    }

                    other => debug!("Unhandled message type: {other:?}"),
                }
            }

            // UDP time-probe echoes: feed into Kalman filter with UDP noise model.
            udp_time_result = recv_optional_udp_time(&mut udp_time_rx) => {
                if let Some((t_sent, t_recv, t_server_recv)) = udp_time_result {
                    let server_lat_us = t_server_recv - t_sent;
                    time_provider.update_udp(t_sent, t_recv, server_lat_us);
                    if let Some(offset) = playback_offset.as_ref() {
                        offset.store(time_provider.total_offset_us(), std::sync::atomic::Ordering::Relaxed);
                    }
                    debug!(
                        rtt_us = t_recv - t_sent,
                        offset_us = time_provider.offset_us(),
                        "UDP time probe echo processed"
                    );
                }
            }

            // RTP/UDP media path: WireChunk payloads received from UDP socket
            udp_event = recv_optional_udp(&mut udp_chunk_rx) => {
                match udp_event {
                    Some(UdpMediaEvent::Packet { sequence, timestamp, payload }) => {
                        rtp_packets_received = rtp_packets_received.saturating_add(1);
                        let mut skipped = 0u16;
                        if let Some(last) = last_rtp_sequence {
                            let diff = sequence.wrapping_sub(last);
                            if diff == 0 {
                                continue;
                            }
                            if diff >= 0x8000 {
                                debug!(
                                    last_sequence = last,
                                    sequence,
                                    "Dropping late or out-of-order RTP packet"
                                );
                                continue;
                            }
                            skipped = diff.saturating_sub(1);
                            if skipped > 0 {
                                rtp_sequence_gaps =
                                    rtp_sequence_gaps.saturating_add(skipped as u32);
                            }
                        }

                        let chunk = sonium_protocol::messages::WireChunk::decode(&payload)?;
                        if let (Some(dec), Some(_pl), Some(buf)) =
                            (decoder.as_mut(), player.as_mut(), sync_buf.as_mut())
                        {
                            if skipped > 0 {
                                let conceal_count = skipped.min(MAX_CONCEALMENT_PACKETS_PER_GAP);
                                let interval_us = last_rtp_timestamp
                                    .and_then(|last_timestamp| {
                                        let timestamp_delta = timestamp.wrapping_sub(last_timestamp);
                                        let packets = u32::from(skipped) + 1;
                                        if packets == 0 {
                                            None
                                        } else {
                                            Some(
                                                ((timestamp_delta as u64)
                                                    .saturating_mul(1_000_000)
                                                    / RTP_CLOCK_RATE
                                                    / packets as u64)
                                                    .clamp(10_000, 60_000)
                                                    as i64,
                                            )
                                        }
                                    })
                                    .unwrap_or(20_000);
                                let current_playout_us = chunk.timestamp.to_micros()
                                    + playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) * 1000;
                                let first_missing_back = i64::from(conceal_count);
                                // Snapshot server time once for the whole concealment burst;
                                // also used as the arrival timestamp in SyncBuffer::push.
                                let now_server = time_provider.to_server_time(now_us());
                                // Mirror the stale-drop threshold from SyncBuffer::pop_ready so
                                // we never insert a frame that would be discarded immediately.
                                let target_buffer_us =
                                    playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) * 1000;
                                let stale_threshold_us =
                                    (target_buffer_us / 2).clamp(100_000, 2_000_000);
                                for i in 0..conceal_count {
                                    let playout_us = current_playout_us
                                        - (first_missing_back - i64::from(i)) * interval_us;
                                    // Always call decode_missing to advance the Opus decoder's
                                    // internal PLC state, even when we will not queue the frame.
                                    let mut samples = Vec::new();
                                    dec.decode_missing((interval_us / 1000) as u32, &mut samples)?;
                                    // Drop frames whose playout window has already passed.
                                    if playout_us + interval_us < now_server - stale_threshold_us {
                                        continue;
                                    }
                                    soft_volume.apply(
                                        &mut samples,
                                        dec.sample_format().channels as usize,
                                        volume,
                                        muted,
                                    );
                                    if let Some(ref mut eq) = eq_processor {
                                        eq.apply(&mut samples);
                                    }
                                    let pcm_chunk = PcmChunk::new(playout_us, samples, dec.sample_format());
                                    if let Some(playback) = playback_handle.as_ref() {
                                        playback.push(pcm_chunk, now_server);
                                    } else {
                                        buf.push(pcm_chunk, now_server);
                                    }
                                    rtp_concealed_packets =
                                        rtp_concealed_packets.saturating_add(1);
                                }
                            }

                            let mut samples = Vec::new();
                            if let Err(e) = dec.decode(&chunk.data, &mut samples) {
                                warn!("Dropping undecodable RTP audio chunk: {e}");
                                rtp_decode_error_count = rtp_decode_error_count.saturating_add(1);
                                samples.clear();
                            }
                            let channels = dec.sample_format().channels as usize;
                            soft_volume.apply(&mut samples, channels, volume, muted);
                            if let Some(ref mut eq) = eq_processor {
                                eq.apply(&mut samples);
                            }
                            let playout_us = chunk.timestamp.to_micros()
                                + playout_delay_ms(server_buffer_ms, cfg.latency_ms, server_latency_ms) * 1000;
                            let now_server = time_provider.to_server_time(now_us());
                            if !samples.is_empty() {
                                let pcm_chunk = PcmChunk::new(playout_us, samples, dec.sample_format());
                                if let Some(playback) = playback_handle.as_ref() {
                                    playback.push(pcm_chunk, now_server);
                                } else if let Some(buf) = sync_buf.as_mut() {
                                    buf.push(pcm_chunk, now_server);
                                }
                            }
                        }
                        last_rtp_sequence = Some(sequence);
                        last_rtp_timestamp = Some(timestamp);
                    }
                    Some(UdpMediaEvent::DecodeError) => {
                        rtp_decode_error_count = rtp_decode_error_count.saturating_add(1);
                    }
                    None => {}
                }
            }
        }
    };

    read_task.abort();
    writer_task.abort();
    if let Some(task) = udp_recv_task {
        task.abort();
    }
    if let Some(task) = udp_time_task {
        task.abort();
    }
    result
}

struct AnnouncementAckQueue {
    ctrl_tx: mpsc::Sender<Vec<u8>>,
    last_enqueued: Option<(String, String, u8, i64)>,
}

impl AnnouncementAckQueue {
    fn new(ctrl_tx: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            ctrl_tx,
            last_enqueued: None,
        }
    }

    fn send(
        &mut self,
        acknowledgements: Vec<sonium_protocol::messages::AnnouncementControlV1>,
    ) -> bool {
        for acknowledgement in acknowledgements {
            let fingerprint = (
                acknowledgement.announcement_id.clone(),
                acknowledgement.group_id.clone(),
                announcement_lifecycle_rank(acknowledgement.lifecycle),
                acknowledgement.scheduled_at_ms,
            );
            if self.last_enqueued.as_ref() == Some(&fingerprint) {
                continue;
            }
            if self
                .ctrl_tx
                .try_send(Message::AnnouncementControl(acknowledgement).encode())
                .is_err()
            {
                return false;
            }
            self.last_enqueued = Some(fingerprint);
        }
        true
    }
}

fn announcement_lifecycle_rank(lifecycle: sonium_protocol::messages::AnnouncementLifecycle) -> u8 {
    match lifecycle {
        sonium_protocol::messages::AnnouncementLifecycle::Scheduled => 0,
        sonium_protocol::messages::AnnouncementLifecycle::Started => 1,
        sonium_protocol::messages::AnnouncementLifecycle::Completed => 2,
        sonium_protocol::messages::AnnouncementLifecycle::Cancelled => 3,
        sonium_protocol::messages::AnnouncementLifecycle::Failed => 4,
    }
}

fn configure_tcp_stream(stream: &TcpStream) {
    let sock = SockRef::from(stream);

    // Bump the receive buffer so the kernel can absorb bursty audio arrivals.
    // 256 KB matches the server's SO_SNDBUF setting.
    if let Err(e) = sock.set_recv_buffer_size(262_144) {
        warn!("Could not set TCP SO_RCVBUF: {e}");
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

/// Queue a time-sync request through the writer channel.
///
/// The `Timestamp::now()` embedded in the header is captured *here* (at queue
/// time), not at the actual TCP send time.  This is correct: the NTP-like
/// clock-sync algorithm measures client→server→client transit, which starts
/// when we create the message, not when the kernel puts it on the wire.
fn queue_time_request(
    ctrl_tx: &mpsc::Sender<Vec<u8>>,
    sync_seq: &mut u16,
    pending_time: &mut Option<(u16, i64)>,
) {
    *sync_seq = sync_seq.wrapping_add(1);
    let mut hdr = MessageHeader::new(MessageType::Time, 8);
    hdr.id = *sync_seq;
    let sent_us = hdr.sent.to_micros();
    let msg = Message::Time(TimeMsg::zero()).encode_with_header(hdr);
    if ctrl_tx.try_send(msg).is_ok() {
        *pending_time = Some((*sync_seq, sent_us));
    }
}

async fn read_exact_with_timeout(reader: &mut OwnedReadHalf, buf: &mut [u8]) -> anyhow::Result<()> {
    match timeout(READ_TIMEOUT, reader.read_exact(buf)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(anyhow::anyhow!("read timed out after {:?}", READ_TIMEOUT)),
    }
}

async fn write_all_with_timeout(writer: &mut OwnedWriteHalf, buf: &[u8]) -> anyhow::Result<()> {
    match timeout(WRITE_TIMEOUT, writer.write_all(buf)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(anyhow::anyhow!("write timed out after {:?}", WRITE_TIMEOUT)),
    }
}

async fn socket_reader(mut reader: OwnedReadHalf, tx: mpsc::UnboundedSender<IncomingFrame>) {
    loop {
        let mut hdr_buf = [0u8; HEADER_SIZE];
        if let Err(e) = read_exact_with_timeout(&mut reader, &mut hdr_buf).await {
            let _ = tx.send(IncomingFrame::Closed(e.to_string()));
            break;
        }

        let hdr = match MessageHeader::from_bytes(&hdr_buf) {
            Ok(hdr) => hdr,
            Err(e) => {
                let _ = tx.send(IncomingFrame::Closed(format!("invalid header: {e}")));
                break;
            }
        };

        let payload_size = match validate_payload_size(&hdr) {
            Ok(size) => size,
            Err(e) => {
                let _ = tx.send(IncomingFrame::Closed(e.to_string()));
                break;
            }
        };

        let mut payload = vec![0u8; payload_size];
        if let Err(e) = read_exact_with_timeout(&mut reader, &mut payload).await {
            let _ = tx.send(IncomingFrame::Closed(format!("error reading payload: {e}")));
            break;
        }

        if tx.send(IncomingFrame::Message(hdr, payload)).is_err() {
            break;
        }
    }
}

async fn recv_optional_udp(
    rx: &mut Option<tokio_mpsc::UnboundedReceiver<UdpMediaEvent>>,
) -> Option<UdpMediaEvent> {
    match rx.as_mut() {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

async fn recv_optional_udp_time(
    rx: &mut Option<tokio_mpsc::UnboundedReceiver<(i64, i64, i64)>>,
) -> Option<(i64, i64, i64)> {
    match rx.as_mut() {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

/// Sends periodic UDP time probes to the server and forwards echoes back via `result_tx`.
///
/// Uses a dedicated UDP socket (separate from the audio path) so probe RTTs
/// are not contaminated by audio packet scheduling delays.
/// The server's NackRouter loop handles `0xD0` packets and echoes `0xD1` responses.
async fn udp_time_probe_loop(
    server_addr: std::net::SocketAddr,
    result_tx: tokio_mpsc::UnboundedSender<(i64, i64, i64)>,
) {
    let sock = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => {
            warn!("UDP time-probe: failed to bind socket: {e}");
            return;
        }
    };
    let mut seq: u16 = 0;
    let mut probe_tick = tokio::time::interval(tokio::time::Duration::from_millis(200));
    let mut recv_buf = [0u8; 64];

    loop {
        tokio::select! {
            _ = probe_tick.tick() => {
                let t_sent = now_us();
                let probe = encode_time_probe(seq, t_sent);
                if let Err(e) = sock.send_to(&probe, server_addr).await {
                    warn!("UDP time-probe send error: {e}");
                }
                seq = seq.wrapping_add(1);
            }
            result = sock.recv_from(&mut recv_buf) => {
                match result {
                    Ok((n, _from)) => {
                        let t_recv = now_us();
                        if let Some((_seq, t_sent, t_server_recv)) =
                            decode_time_echo(&recv_buf[..n])
                        {
                            if result_tx.send((t_sent, t_recv, t_server_recv)).is_err() {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        warn!("UDP time-probe recv error: {e}");
                    }
                }
            }
        }
    }
}

/// Client-side software volume.
///
/// Uses the same exponential curve as Snapcast's software mixer so that the
/// 0-100 slider (and Home Assistant's `volume_level`) feels perceptually even,
/// and ramps gain changes across a chunk so volume/mute changes never click.
#[derive(Default)]
struct SoftVolume {
    gain: Option<f32>,
}

impl SoftVolume {
    fn target_gain(volume: u8, muted: bool) -> f32 {
        if muted {
            return 0.0;
        }
        let v = f32::from(volume.min(100)) / 100.0;
        // (10^v - 1) / 9: 0 -> 0, 0.5 -> ~0.24 (-12 dB), 1 -> 1.
        (10f32.powf(v) - 1.0) / 9.0
    }

    fn apply(&mut self, samples: &mut [i16], channels: usize, volume: u8, muted: bool) {
        let target = Self::target_gain(volume, muted);
        let start = self.gain.unwrap_or(target);
        self.gain = Some(target);

        let channels = channels.max(1);
        let frames = samples.len() / channels;
        if frames == 0 {
            return;
        }

        if (start - target).abs() < 1e-6 {
            if target >= 1.0 {
                return;
            }
            if target <= 0.0 {
                samples.fill(0);
                return;
            }
            for sample in samples.iter_mut() {
                *sample = (f32::from(*sample) * target) as i16;
            }
            return;
        }

        // Linear gain ramp over the chunk (10-60 ms) — inaudible, click-free.
        let step = (target - start) / frames as f32;
        for (i, frame) in samples.chunks_mut(channels).enumerate() {
            let gain = start + step * (i + 1) as f32;
            for sample in frame {
                *sample = (f32::from(*sample) * gain) as i16;
            }
        }
    }
}

#[cfg(test)]
mod sync_volume_tests {
    use super::*;

    #[test]
    fn positive_latency_plays_earlier() {
        assert_eq!(playout_delay_ms(200, 0, 0), 200);
        // Bluetooth speaker with 150 ms extra output delay must start 150 ms earlier.
        assert_eq!(playout_delay_ms(200, 150, 0), 50);
        assert_eq!(playout_delay_ms(200, 100, 50), 50);
        // Negative latency delays the client.
        assert_eq!(playout_delay_ms(200, -20, 0), 220);
        // Never schedules before the chunk was captured.
        assert_eq!(playout_delay_ms(100, 300, 0), 0);
        // No overflow on extreme inputs.
        assert_eq!(
            playout_delay_ms(i32::MAX, i32::MIN, 0),
            i64::from(i32::MAX) * 2 + 1
        );
    }

    #[test]
    fn soft_volume_curve_endpoints() {
        assert_eq!(SoftVolume::target_gain(100, false), 1.0);
        assert_eq!(SoftVolume::target_gain(0, false), 0.0);
        assert_eq!(SoftVolume::target_gain(80, true), 0.0);
        let half = SoftVolume::target_gain(50, false);
        assert!(
            (0.2..0.3).contains(&half),
            "50% should be about -12 dB, got {half}"
        );
    }

    #[test]
    fn soft_volume_ramps_instead_of_jumping() {
        let mut vol = SoftVolume::default();
        let mut first = vec![10_000i16; 8];
        vol.apply(&mut first, 2, 100, false);
        assert!(first.iter().all(|s| *s == 10_000));

        // Mute: gain ramps down across the chunk and ends at silence.
        let mut chunk = vec![10_000i16; 8];
        vol.apply(&mut chunk, 2, 100, true);
        assert!(chunk[0] > 0 && chunk[0] < 10_000);
        assert_eq!(chunk[6], 0);
        assert_eq!(chunk[7], 0);
        for pair in chunk.chunks(2).collect::<Vec<_>>().windows(2) {
            assert!(pair[1][0] <= pair[0][0]);
        }

        // Stays muted afterwards.
        let mut next = vec![10_000i16; 8];
        vol.apply(&mut next, 2, 100, true);
        assert!(next.iter().all(|s| *s == 0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonium_common::config::{validate_client_id, MAX_CLIENT_ID_LEN};

    #[test]
    fn client_id_normalizes_fqdn_hostname_into_the_protocol_charset() {
        let id = client_id_from_hostname("living.room.example", 7);

        assert_eq!(id, "living-room-example-7");
        assert!(validate_client_id(&id).is_ok());
    }

    #[test]
    fn long_hostnames_are_stably_bounded_without_colliding_on_the_prefix() {
        let first_host = format!("{}-a.example.internal", "a".repeat(120));
        let second_host = format!("{}-b.example.internal", "a".repeat(120));
        let first = client_id_from_hostname(&first_host, 42);
        let second = client_id_from_hostname(&second_host, 42);

        assert!(first.len() <= MAX_CLIENT_ID_LEN);
        assert!(validate_client_id(&first).is_ok());
        assert_eq!(first, client_id_from_hostname(&first_host, 42));
        assert_ne!(first, second);
    }

    #[test]
    fn announcement_ack_batch_is_encoded_on_the_existing_control_writer() {
        use sonium_protocol::messages::{AnnouncementControlV1, AnnouncementLifecycle};

        let (tx, mut rx) = mpsc::channel(2);
        let mut acknowledgements = AnnouncementAckQueue::new(tx);
        let acknowledgement = AnnouncementControlV1 {
            version: 1,
            announcement_id: "doorbell".into(),
            group_id: "default".into(),
            lifecycle: AnnouncementLifecycle::Started,
            scheduled_at_ms: 10_250,
            max_duration_ms: 1_000,
            intent: None,
        };

        assert!(acknowledgements.send(vec![acknowledgement.clone()]));
        let bytes = rx.try_recv().unwrap();
        let header = MessageHeader::from_bytes(&bytes[..HEADER_SIZE]).unwrap();
        let decoded = Message::from_payload(&header, &bytes[HEADER_SIZE..]).unwrap();
        assert!(matches!(
            decoded,
            Message::AnnouncementControl(message) if message == acknowledgement
        ));
    }

    #[test]
    fn announcement_ack_queue_is_bounded_and_coalesces_exact_replays() {
        use sonium_protocol::messages::{AnnouncementControlV1, AnnouncementLifecycle};

        let (tx, mut rx) = mpsc::channel(1);
        let mut queue = AnnouncementAckQueue::new(tx);
        let scheduled = AnnouncementControlV1 {
            version: 1,
            announcement_id: "doorbell".into(),
            group_id: "default".into(),
            lifecycle: AnnouncementLifecycle::Scheduled,
            scheduled_at_ms: 10_250,
            max_duration_ms: 1_000,
            intent: None,
        };

        assert!(queue.send(vec![scheduled.clone()]));
        assert!(queue.send(vec![scheduled.clone()]));

        let mut started = scheduled;
        started.lifecycle = AnnouncementLifecycle::Started;
        assert!(!queue.send(vec![started]));
        assert!(rx.try_recv().is_ok());
    }
}
