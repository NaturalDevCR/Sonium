//! Playout buffer of a stream and its automatic tuning.
//!
//! The buffer decides *when* a chunk is played, so every client of a stream has
//! to use the same one to stay in sync. It therefore belongs to the stream:
//! health reports from any client may move it, and it moves for all of them.
//!
//! Clients with speaker processing play earlier to make up for its latency, which
//! costs them that much of the buffer. The stream therefore adds the highest
//! latency of its listeners as a reserve, again for all of them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sonium_common::config::ServerConfig;
use sonium_protocol::messages::HealthReport;
use tokio::sync::watch;

const RTP_BURST_THRESHOLD: u32 = 6;
const STALE_BURST_THRESHOLD: u32 = 4;
/// How long every client must report clean playback before the buffer shrinks.
const QUIET_BEFORE_STEP_DOWN: Duration = Duration::from_secs(16);
/// Moving the buffer makes clients skip or wait once. Reports covering that
/// moment (they are sent every 2 s) say nothing about the new value.
const SETTLE: Duration = Duration::from_secs(5);

/// No processing needs more; a client that claims to must not stall the stream.
const MAX_RESERVE_MS: u32 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Parts {
    /// Against the jitter of the network.
    base_ms: u32,
    /// For the speaker processing of the listeners.
    reserve_ms: u32,
}

/// Playout buffer shared by every session that plays a stream.
pub struct StreamBuffer {
    parts: watch::Sender<Parts>,
    /// What the processing of every session's client needs, in ms.
    needs: Mutex<HashMap<u64, u32>>,
    pace: Mutex<Pace>,
}

struct Pace {
    last_adjust: Option<Instant>,
    /// Last time any client was not perfectly clean.
    last_problem: Instant,
}

impl StreamBuffer {
    pub fn new(ms: u32) -> Self {
        Self {
            parts: watch::Sender::new(Parts {
                base_ms: ms,
                reserve_ms: 0,
            }),
            needs: Mutex::default(),
            pace: Mutex::new(Pace {
                last_adjust: None,
                last_problem: Instant::now(),
            }),
        }
    }

    pub fn ms(&self) -> u32 {
        let parts = *self.parts.borrow();
        parts.base_ms.saturating_add(parts.reserve_ms)
    }

    fn base_ms(&self) -> u32 {
        self.parts.borrow().base_ms
    }

    fn set_base_ms(&self, base_ms: u32) {
        self.parts.send_modify(|parts| parts.base_ms = base_ms);
    }

    fn set_reserve_ms(&self, reserve_ms: u32) {
        self.parts.send_if_modified(|parts| {
            let changed = parts.reserve_ms != reserve_ms;
            parts.reserve_ms = reserve_ms;
            changed
        });
    }

    /// Grows at once, because the client is short of time already. Shrinking can
    /// wait until nobody hears it, see [`Self::settle`].
    fn need(&self, session: u64, ms: u32) {
        let mut needs = self.needs.lock();
        needs.insert(session, ms);
        let highest = needs.values().copied().max().unwrap_or(0);
        if highest > self.parts.borrow().reserve_ms {
            self.set_reserve_ms(highest);
        }
    }

    fn join(&self, session: u64, ms: u32) {
        let first = {
            let mut needs = self.needs.lock();
            let first = needs.is_empty();
            needs.insert(session, ms);
            first
        };
        if first {
            self.set_reserve_ms(ms);
        } else {
            self.need(session, ms);
        }
    }

    fn leave(&self, session: u64) {
        self.needs.lock().remove(&session);
    }

    /// Nothing plays: give back what no listener needs any more.
    fn settle(&self) {
        let highest = self.needs.lock().values().copied().max().unwrap_or(0);
        self.set_reserve_ms(highest);
    }
}

/// One session's view of the buffer it plays with.
pub struct SessionBuffer {
    session: u64,
    /// Latency of the client's processing, rounded up.
    need_ms: u32,
    source: Option<(Arc<StreamBuffer>, watch::Receiver<Parts>)>,
    fallback_ms: u32,
    tuner: AutoBufferTuner,
}

impl SessionBuffer {
    /// `buffer` is `None` while the session's stream does not exist.
    pub fn new(buffer: Option<Arc<StreamBuffer>>, cfg: &ServerConfig) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut this = Self {
            session: NEXT.fetch_add(1, Ordering::Relaxed),
            need_ms: 0,
            source: None,
            fallback_ms: cfg.server.audio.buffer_ms,
            tuner: AutoBufferTuner::from_config(cfg),
        };
        this.follow(buffer);
        this
    }

    /// Use the buffer of another stream. Following the same one is a no-op.
    pub fn follow(&mut self, buffer: Option<Arc<StreamBuffer>>) {
        if let (Some((old, _)), Some(new)) = (&self.source, &buffer) {
            if Arc::ptr_eq(old, new) {
                return;
            }
        }
        if let Some((old, _)) = self.source.take() {
            old.leave(self.session);
        }
        self.source = buffer.map(|buffer| {
            buffer.join(self.session, self.need_ms);
            let rx = buffer.parts.subscribe();
            (buffer, rx)
        });
        self.tuner.listening_since = Instant::now();
    }

    pub fn ms(&self) -> u32 {
        self.source
            .as_ref()
            .map_or(self.fallback_ms, |(buffer, _)| buffer.ms())
    }

    /// The part of [`Self::ms`] that makes up for speaker processing.
    pub fn reserve_ms(&self) -> u32 {
        self.source
            .as_ref()
            .map_or(0, |(buffer, _)| buffer.parts.borrow().reserve_ms)
    }

    /// The client reported how long its speaker processing takes.
    pub fn set_processing_latency(&mut self, latency_us: u32) {
        self.need_ms = latency_us.div_ceil(1_000).min(MAX_RESERVE_MS);
        if let Some((buffer, _)) = &self.source {
            buffer.need(self.session, self.need_ms);
        }
    }

    /// The stream stopped, so the buffer may shrink without anybody hearing it.
    pub fn settle(&self) {
        if let Some((buffer, _)) = &self.source {
            buffer.settle();
        }
    }

    /// Resolves when any client of the stream made the buffer move.
    pub async fn changed(&mut self) {
        if let Some((_, rx)) = self.source.as_mut() {
            if rx.changed().await.is_ok() {
                return;
            }
        }
        std::future::pending().await
    }

    /// Feed a health report of this session's client to the tuner.
    pub fn on_health(&mut self, report: &HealthReport) {
        if let Some((buffer, _)) = &self.source {
            self.tuner.on_health(report, buffer, Instant::now());
        }
    }
}

impl Drop for SessionBuffer {
    fn drop(&mut self) {
        if let Some((buffer, _)) = &self.source {
            buffer.leave(self.session);
        }
    }
}

#[derive(Debug)]
struct AutoBufferTuner {
    enabled: bool,
    min_ms: u32,
    max_ms: u32,
    step_up_ms: u32,
    step_down_ms: u32,
    cooldown: Duration,
    listening_since: Instant,
    last_rtp_gaps: u32,
    last_rtp_concealed: u32,
    last_rtp_decode_errors: u32,
}

impl AutoBufferTuner {
    fn from_config(cfg: &ServerConfig) -> Self {
        let min_ms = cfg.server.auto_buffer.min_ms.max(40);
        let max_ms = cfg.server.auto_buffer.max_ms.max(min_ms);
        Self {
            enabled: cfg.server.auto_buffer.enabled,
            min_ms,
            max_ms,
            step_up_ms: cfg.server.auto_buffer.step_up_ms.max(20),
            step_down_ms: cfg.server.auto_buffer.step_down_ms.max(10),
            cooldown: Duration::from_millis(cfg.server.auto_buffer.cooldown_ms.max(1_000)),
            listening_since: Instant::now(),
            last_rtp_gaps: 0,
            last_rtp_concealed: 0,
            last_rtp_decode_errors: 0,
        }
    }

    /// Returns the new buffer when this report made it move.
    fn on_health(
        &mut self,
        report: &HealthReport,
        buffer: &StreamBuffer,
        now: Instant,
    ) -> Option<u32> {
        if !self.enabled {
            return None;
        }

        // Underruns and stale drops count from the previous report; the RTP
        // counters grow for the whole connection.
        let rtp_gaps = report.rtp_sequence_gaps.saturating_sub(self.last_rtp_gaps);
        let rtp_concealed = report
            .rtp_concealed_packets
            .saturating_sub(self.last_rtp_concealed);
        let rtp_decode_errors = report
            .rtp_decode_error_count
            .saturating_sub(self.last_rtp_decode_errors);
        self.last_rtp_gaps = report.rtp_sequence_gaps;
        self.last_rtp_concealed = report.rtp_concealed_packets;
        self.last_rtp_decode_errors = report.rtp_decode_error_count;

        // Nothing queued: the music is paused, and running dry was expected.
        if report.total_playout_queue_ms() == 0 {
            return None;
        }
        let listening = now.saturating_duration_since(self.listening_since);
        if listening < self.cooldown {
            return None;
        }

        let mut pace = buffer.pace.lock();
        if pace
            .last_adjust
            .is_some_and(|at| now.saturating_duration_since(at) < self.cooldown.max(SETTLE))
        {
            return None;
        }

        let current_ms = buffer.base_ms();
        let high_jitter = report.jitter_ms > (current_ms.saturating_mul(7) / 10).max(80);
        let low_jitter = report.jitter_ms < (current_ms.saturating_mul(35) / 100).max(40);
        let severe = report.underrun_count > 0
            || report.stale_drop_count > STALE_BURST_THRESHOLD
            || rtp_gaps > RTP_BURST_THRESHOLD
            || rtp_concealed > RTP_BURST_THRESHOLD
            || rtp_decode_errors > 0;
        let unhealthy = severe || report.stale_drop_count > 0 || high_jitter;

        let next_ms = if unhealthy {
            pace.last_problem = now;
            let step = if severe {
                self.step_up_ms.saturating_mul(2)
            } else {
                self.step_up_ms
            };
            current_ms
                .saturating_add(step)
                .min(self.max_ms)
                .max(current_ms)
        } else if rtp_gaps > 0 || rtp_concealed > 0 || !low_jitter {
            pace.last_problem = now;
            current_ms
        } else {
            let quiet_since = pace
                .last_adjust
                .map_or(pace.last_problem, |at| at.max(pace.last_problem));
            let quiet = now.saturating_duration_since(quiet_since).min(listening);
            if quiet < QUIET_BEFORE_STEP_DOWN {
                current_ms
            } else {
                current_ms
                    .saturating_sub(self.step_down_ms)
                    .max(self.min_ms)
                    .min(current_ms)
            }
        };

        if next_ms == current_ms {
            return None;
        }
        pace.last_adjust = Some(now);
        buffer.set_base_ms(next_ms);
        Some(next_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOLDOWN: Duration = Duration::from_secs(8);

    fn tuner(listening_since: Instant) -> AutoBufferTuner {
        AutoBufferTuner {
            enabled: true,
            min_ms: 1200,
            max_ms: 2400,
            step_up_ms: 200,
            step_down_ms: 50,
            cooldown: COOLDOWN,
            listening_since,
            last_rtp_gaps: 0,
            last_rtp_concealed: 0,
            last_rtp_decode_errors: 0,
        }
    }

    fn report(stale_drops: u32, gaps: u32, concealed: u32) -> HealthReport {
        HealthReport::new(0, 0, stale_drops, 1000, 0, 0)
            .with_rtp_metrics(10_000, gaps, 0, concealed)
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn steps_up_every_time_a_client_reports_late_chunks() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);
        let mut t = tuner(start);
        let late = report(1, 0, 0);

        assert_eq!(t.on_health(&late, &buffer, start + secs(10)), Some(1400));
        assert_eq!(t.on_health(&late, &buffer, start + secs(12)), None);
        assert_eq!(t.on_health(&late, &buffer, start + secs(20)), Some(1600));
        assert_eq!(buffer.ms(), 1600);
    }

    #[test]
    fn uses_a_larger_step_for_an_rtp_burst() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);
        let burst = report(0, RTP_BURST_THRESHOLD + 1, 0);

        let next = tuner(start).on_health(&burst, &buffer, start + secs(10));
        assert_eq!(next, Some(1600));
    }

    #[test]
    fn step_up_saturates_at_the_configured_maximum() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(u32::MAX - 1);
        let mut t = tuner(start);
        t.max_ms = u32::MAX;
        t.step_up_ms = u32::MAX;

        let next = t.on_health(&report(1, 0, 0), &buffer, start + secs(10));
        assert_eq!(next, Some(u32::MAX));
    }

    #[test]
    fn a_fixed_buffer_above_the_maximum_is_never_lowered_by_a_problem() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(5000);

        let next = tuner(start).on_health(&report(1, 0, 0), &buffer, start + secs(10));
        assert_eq!(next, None);
        assert_eq!(buffer.ms(), 5000);
    }

    #[test]
    fn two_clients_with_the_same_problem_raise_the_buffer_once() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);
        let late = report(1, 0, 0);

        let first = tuner(start).on_health(&late, &buffer, start + secs(10));
        let second = tuner(start).on_health(&late, &buffer, start + secs(11));
        assert_eq!((first, second), (Some(1400), None));
    }

    #[test]
    fn steps_down_only_while_every_client_is_clean() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1600);
        let (mut good, mut bad) = (tuner(start), tuner(start));
        let clean = report(0, 0, 0);

        // `bad` loses a packet now and then: not worth more buffer, but not
        // clean enough for less.
        for i in 1..=30 {
            let now = start + secs(i * 2);
            let lossy = report(0, i as u32, 0);
            assert_eq!(good.on_health(&clean, &buffer, now), None);
            assert_eq!(bad.on_health(&lossy, &buffer, now), None);
        }
        let settled = start + secs(60);
        let stable = report(0, 30, 0);
        for i in 1..8 {
            assert_eq!(bad.on_health(&stable, &buffer, settled + secs(i * 2)), None);
        }
        let next = good.on_health(&clean, &buffer, settled + secs(16));
        assert_eq!(next, Some(1550));
    }

    #[test]
    fn pausing_the_music_does_not_raise_the_buffer() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);
        let ran_dry = HealthReport::new(1, 0, 0, 0, 0, 0);

        let next = tuner(start).on_health(&ran_dry, &buffer, start + secs(10));
        assert_eq!(next, None);
    }

    #[test]
    fn a_client_that_just_joined_does_not_move_the_buffer() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);

        let next = tuner(start).on_health(&report(9, 0, 0), &buffer, start + secs(2));
        assert_eq!(next, None);
    }

    #[test]
    fn disabled_tuning_leaves_the_buffer_alone() {
        let start = Instant::now();
        let buffer = StreamBuffer::new(1200);
        let mut t = tuner(start);
        t.enabled = false;

        assert_eq!(
            t.on_health(&report(9, 0, 0), &buffer, start + secs(60)),
            None
        );
    }

    fn session(buffer: &Arc<StreamBuffer>) -> SessionBuffer {
        SessionBuffer::new(Some(buffer.clone()), &ServerConfig::default())
    }

    #[test]
    fn speaker_processing_moves_the_buffer_for_every_listener() {
        let buffer = Arc::new(StreamBuffer::new(1000));
        let (mut with_dsp, plain) = (session(&buffer), session(&buffer));
        with_dsp.set_processing_latency(5_146);
        assert_eq!((with_dsp.ms(), plain.ms()), (1006, 1006));
        assert_eq!(plain.reserve_ms(), 6);

        let mut longer = session(&buffer);
        longer.set_processing_latency(20_000);
        assert_eq!(plain.ms(), 1020);
    }

    #[test]
    fn the_reserve_only_shrinks_while_nothing_plays() {
        let buffer = Arc::new(StreamBuffer::new(1000));
        let (mut with_dsp, plain) = (session(&buffer), session(&buffer));
        with_dsp.set_processing_latency(5_146);
        with_dsp.set_processing_latency(0);
        assert_eq!(plain.ms(), 1006, "others would hear it");
        plain.settle();
        assert_eq!(plain.ms(), 1000);

        with_dsp.set_processing_latency(5_146);
        drop(with_dsp);
        assert_eq!(plain.ms(), 1006);
        plain.settle();
        assert_eq!(plain.ms(), 1000);
    }

    #[test]
    fn the_need_follows_a_client_to_another_stream() {
        let (a, b) = (
            Arc::new(StreamBuffer::new(1000)),
            Arc::new(StreamBuffer::new(400)),
        );
        let mut client = session(&a);
        client.set_processing_latency(5_146);
        client.follow(Some(b.clone()));
        assert_eq!(client.ms(), 406);
        drop(client);
        // Nobody listens any more, so the next one starts afresh.
        assert_eq!(session(&a).ms(), 1000);
    }

    #[test]
    fn a_wrong_report_cannot_stall_the_stream() {
        let buffer = Arc::new(StreamBuffer::new(1000));
        session(&buffer).set_processing_latency(u32::MAX);
        assert_eq!(buffer.ms(), 1500);
    }

    #[test]
    fn automatic_tuning_leaves_the_reserve_alone() {
        let start = Instant::now();
        let buffer = Arc::new(StreamBuffer::new(2400));
        let mut client = session(&buffer);
        client.set_processing_latency(6_000);
        let next = tuner(start).on_health(&report(9, 0, 0), &buffer, start + secs(10));
        assert_eq!(next, None, "already at the maximum");
        assert_eq!(buffer.ms(), 2406);
    }
}
