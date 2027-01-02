use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tracing::{debug, info, warn};

use sonium_common::{SampleFormat, SoniumError};
use sonium_sync::time_provider::now_us;
use sonium_sync::{PcmChunk, SyncBuffer};

use crate::ducking::DuckGain;

use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

/// Audio output backed by the system default device via CPAL.
///
/// The CPAL stream lives on a dedicated OS thread to avoid `!Send` issues on
/// macOS (CoreAudio streams must be created and used on the same thread).
/// PCM samples are normally pulled from a server-timestamped playback timeline
/// directly inside the audio callback.  A legacy ring-buffer write path remains
/// for simple fallback use.
///
/// **Hotplug recovery:** when a device error occurs (e.g. USB DAC
/// disconnected), the audio thread automatically retries opening the stream
/// with exponential backoff (100 ms → 5 s).  `Player::write()` silently
/// drops samples while the device is unavailable — no panics, no hangs.
///
/// Dropping `Player` closes the keep-alive sender, which unblocks the audio
/// thread so the stream is stopped and the thread exits cleanly.
#[derive(Debug, Default)]
struct HealthState {
    underrun_count: AtomicU32,
    overrun_count: AtomicU32,
    callback_starvation_count: AtomicU32,
    audio_callback_xrun_count: AtomicU32,
    drift_drop_count: AtomicU64,
    drift_dup_count: AtomicU64,
    /// Tracks the duration (Instant pre/post) of each audio callback in µs.
    /// Used to produce `callback_xrun_us_p99` in HealthReport.
    callback_duration_tracker: Mutex<sonium_sync::PlayoutErrorTracker>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PlayerHealth {
    pub underrun_count: u32,
    pub overrun_count: u32,
    pub callback_starvation_count: u32,
    pub audio_callback_xrun_count: u32,
    pub drift_drop_count: u64,
    pub drift_dup_count: u64,
    /// P99 of audio callback duration over the rolling window, microseconds.
    pub callback_duration_p99_us: u32,
    /// Latest output device latency reported by the audio backend, microseconds.
    pub output_latency_us: u32,
}

pub struct Player {
    ring: Arc<Mutex<VecDeque<i16>>>,
    fmt: SampleFormat,
    health: Arc<HealthState>,
    max_samples: Arc<AtomicUsize>,
    playback: Option<PlaybackHandle>,
    latest_output_latency_us: Arc<AtomicI64>,
    /// Dropping this disconnects the audio thread's park channel, stopping it.
    _keepalive: SyncSender<()>,
}

#[derive(Clone)]
struct AudioState {
    ring: Arc<Mutex<VecDeque<i16>>>,
    health: Arc<HealthState>,
    playback: Option<PlaybackHandle>,
    latest_output_latency_us: Arc<AtomicI64>,
    duck_gain: DuckGain,
    /// Health of the stream currently open; replaced on every re-open.
    watch: Arc<StreamWatch>,
}

#[derive(Clone)]
pub struct PlaybackHandle {
    inner: Arc<Mutex<PlaybackTimeline>>,
    offset_us: Arc<AtomicI64>,
    latest_output_latency_us: Arc<AtomicI64>,
}

impl PlaybackHandle {
    pub fn new(fmt: SampleFormat, offset_us: Arc<AtomicI64>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PlaybackTimeline::new(fmt))),
            offset_us,
            latest_output_latency_us: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn push(&self, chunk: PcmChunk, arrival_us: i64) {
        self.inner.lock().unwrap().buffer.push(chunk, arrival_us);
    }

    pub fn take_drift_metrics(&self) -> (u64, u64) {
        let mut inner = self.inner.lock().unwrap();
        (
            inner.buffer.take_drift_drop_count(),
            inner.buffer.take_drift_dup_count(),
        )
    }

    pub fn set_target_buffer_ms(&self, buffer_ms: i32) {
        // Delegates to PlaybackTimeline so the resampler is also reset when
        // the target changes (its EMA should start fresh).
        self.inner.lock().unwrap().set_target_buffer_ms(buffer_ms);
    }

    pub fn buffer_depth_us(&self) -> i64 {
        self.inner.lock().unwrap().buffer.buffer_depth_us()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().buffer.is_empty()
    }

    pub fn jitter_us(&self) -> i64 {
        self.inner.lock().unwrap().buffer.jitter_us()
    }

    pub fn playout_error_percentiles_us(&self) -> (u32, u32, u32) {
        self.inner
            .lock()
            .unwrap()
            .buffer
            .playout_error_percentiles_us()
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.buffer.clear();
        inner.current = None;
        inner.continuous = false;
        inner.late_callbacks = 0;
        if let Some(resampler) = &mut inner.resampler {
            resampler.reset();
        }
    }

    pub fn get_report(&self, now_server_us: i64) -> sonium_protocol::messages::HealthReport {
        self.inner.lock().unwrap().buffer.get_report(now_server_us)
    }

    fn fill_i16(
        &self,
        out: &mut [i16],
        info: &cpal::OutputCallbackInfo,
        health: &HealthState,
        fade: &mut FadeState,
    ) {
        let output_latency_us = output_latency_us(info).unwrap_or_else(|| {
            let frames = out.len() / self.inner.lock().unwrap().fmt.channels as usize;
            frames_to_us(frames, self.inner.lock().unwrap().fmt.rate)
        });
        self.latest_output_latency_us
            .store(output_latency_us, Ordering::Relaxed);
        let dac_server_us = now_us() + self.offset_us.load(Ordering::Relaxed) + output_latency_us;
        self.inner
            .lock()
            .unwrap()
            .fill_i16(out, dac_server_us, health, fade);
    }

    fn fill_f32(
        &self,
        out: &mut [f32],
        info: &cpal::OutputCallbackInfo,
        health: &HealthState,
        fade: &mut FadeStateF32,
    ) {
        let output_latency_us = output_latency_us(info).unwrap_or_else(|| {
            let frames = out.len() / self.inner.lock().unwrap().fmt.channels as usize;
            frames_to_us(frames, self.inner.lock().unwrap().fmt.rate)
        });
        self.latest_output_latency_us
            .store(output_latency_us, Ordering::Relaxed);
        let dac_server_us = now_us() + self.offset_us.load(Ordering::Relaxed) + output_latency_us;
        self.inner
            .lock()
            .unwrap()
            .fill_f32(out, dac_server_us, health, fade);
    }

    pub fn latest_output_latency_us(&self) -> i64 {
        self.latest_output_latency_us.load(Ordering::Relaxed)
    }
}

/// Playback errors up to this size are corrected gradually, one frame at a
/// time.  Anything larger is corrected with a single jump.
const HARD_SYNC_US: i64 = 10_000;
/// Consecutive late callbacks needed before audio that is playing is cut, so
/// that one bad DAC timestamp cannot cause a jump.
const HARD_SYNC_CALLBACKS: u8 = 3;
/// Silence inserted at a jump; long enough for the 2 ms fade-out.
const HARD_SYNC_GAP_US: i64 = 2_000;
/// Chunks that do not follow each other this closely were rescheduled: another
/// latency, buffer or speaker processing.  Rounding and the drift of a source
/// stay far below.
const RESCHEDULED_US: i64 = 250;

struct PlaybackTimeline {
    buffer: SyncBuffer,
    current: Option<PcmChunk>,
    fmt: SampleFormat,
    /// The last frame written was audio, not silence.
    continuous: bool,
    /// When the last chunk taken from the buffer ends.
    chunk_end_us: i64,
    late_callbacks: u8,
    /// Adaptive resampler for f32 output; initialised lazily on first f32 callback.
    resampler: Option<AdaptiveResampler>,
}

impl PlaybackTimeline {
    fn new(fmt: SampleFormat) -> Self {
        Self {
            buffer: SyncBuffer::new(fmt),
            current: None,
            fmt,
            continuous: false,
            chunk_end_us: 0,
            late_callbacks: 0,
            resampler: None,
        }
    }

    /// Take the chunk to play at `frame_server_us`.
    ///
    /// While audio is playing, the next chunk may start slightly early: the
    /// frame-level correction absorbs the difference without a gap.  That
    /// correction stops at 2 ms, which is fine for the jitter of DAC timestamps
    /// but not for a schedule that moved: then the chunk starts exactly on time.
    fn next_chunk(&mut self, frame_server_us: i64) -> Option<PcmChunk> {
        let due_us = self.buffer.next_playout_us()?;
        let rescheduled = self.continuous && (due_us - self.chunk_end_us).abs() > RESCHEDULED_US;
        let early_us = if self.continuous && !rescheduled {
            HARD_SYNC_US
        } else {
            0
        };
        if rescheduled {
            self.buffer.skip_to(None, frame_server_us);
        }
        let chunk = self.buffer.pop_due_within(frame_server_us, early_us)?;
        self.chunk_end_us = chunk.current_playout_us() + chunk.remaining_us();
        Some(chunk)
    }

    /// Jump forward when playback is too far behind the server timeline.
    ///
    /// Returns how many frames of silence to emit first, or `None` when no
    /// jump was needed.
    fn hard_sync(&mut self, dac_server_us: i64, health: &HealthState) -> Option<usize> {
        let head_us = self
            .current
            .as_ref()
            .map(PcmChunk::current_playout_us)
            .or_else(|| self.buffer.next_playout_us())?;
        if dac_server_us - head_us <= HARD_SYNC_US {
            self.late_callbacks = 0;
            return None;
        }
        self.late_callbacks = self.late_callbacks.saturating_add(1);
        if self.continuous && self.late_callbacks < HARD_SYNC_CALLBACKS {
            return None;
        }
        self.late_callbacks = 0;
        let gap_us = if self.continuous { HARD_SYNC_GAP_US } else { 0 };
        self.continuous = false;
        let skipped = self
            .buffer
            .skip_to(self.current.take(), dac_server_us + gap_us);
        health
            .drift_drop_count
            .fetch_add(skipped as u64, Ordering::Relaxed);
        Some(us_to_frames(gap_us, self.fmt.rate))
    }

    fn set_target_buffer_ms(&mut self, ms: i32) {
        let was_low_latency = self.is_low_latency();
        self.buffer.set_target_buffer_ms(ms);
        // Only tear down the resampler when crossing the low-latency threshold.
        // Otherwise the server's periodic settings updates would rebuild it
        // every few seconds, producing a click each time from the SincFixedIn
        // initialisation transient.
        if was_low_latency != self.is_low_latency() {
            self.resampler = None;
        }
    }

    /// Buffer targets ≤ 50 ms are considered "low-latency mode" and engage
    /// the rubato resampler for sub-ppm rate correction.  Above that, the
    /// drop/dup mechanism is sufficient and avoids resampler overhead.
    fn is_low_latency(&self) -> bool {
        self.buffer.target_buffer_us() <= 50_000
    }

    fn fill_i16(
        &mut self,
        out: &mut [i16],
        dac_server_us: i64,
        health: &HealthState,
        fade: &mut FadeState,
    ) {
        let channels = self.fmt.channels as usize;
        let gap = self.hard_sync(dac_server_us, health).unwrap_or(0);
        let mut produced_frames = gap.min(out.len() / channels);
        let mut sample_pos = produced_frames * channels;
        for sample in &mut out[..sample_pos] {
            *sample = fade.drain();
        }

        while sample_pos < out.len() {
            let frame_server_us = dac_server_us + frames_to_us(produced_frames, self.fmt.rate);

            if self.current.is_none() {
                self.current = self.next_chunk(frame_server_us);
            }

            let Some(chunk) = self.current.as_mut() else {
                let is_genuine_underrun = self.buffer.is_empty();
                let remaining_frames = (out.len() - sample_pos) / channels;
                let silence_frames = self
                    .buffer
                    .next_playout_us()
                    .and_then(|next| {
                        if next > frame_server_us {
                            Some(us_to_frames(next - frame_server_us, self.fmt.rate))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(remaining_frames)
                    .clamp(1, remaining_frames);
                if is_genuine_underrun && fade.phase == FadePhase::Playing {
                    health.underrun_count.fetch_add(1, Ordering::Relaxed);
                }
                let silence_samples = silence_frames * channels;
                for sample in &mut out[sample_pos..sample_pos + silence_samples] {
                    *sample = fade.drain();
                }
                sample_pos += silence_samples;
                produced_frames += silence_frames;
                self.continuous = false;
                continue;
            };

            // Legacy drop/dup logic remains for i16 path
            let age_us = frame_server_us - chunk.current_playout_us();
            if age_us > 2000 && chunk.remaining_samples() > channels {
                chunk.read_pos += channels;
                health.drift_drop_count.fetch_add(1, Ordering::Relaxed);
            } else if age_us < -2000 {
                let prev_pos = chunk.read_pos.saturating_sub(channels);
                for i in 0..channels {
                    if sample_pos < out.len() {
                        out[sample_pos] = fade.feed(chunk.samples[prev_pos + i]);
                        sample_pos += 1;
                    }
                }
                produced_frames += 1;
                health.drift_dup_count.fetch_add(1, Ordering::Relaxed);
            }

            let remaining_output_frames = (out.len() - sample_pos) / channels;
            let chunk_frames = chunk.remaining_samples() / channels;
            let frames = remaining_output_frames.min(chunk_frames);
            let samples = frames * channels;
            for src in &chunk.samples[chunk.read_pos..chunk.read_pos + samples] {
                out[sample_pos] = fade.feed(*src);
                sample_pos += 1;
            }
            chunk.read_pos += samples;
            produced_frames += frames;
            self.continuous = true;

            if chunk.is_exhausted() {
                self.current = None;
            }
        }
    }

    /// Fill an f32 output buffer.
    ///
    /// Dispatches to one of two correction paths based on the current target
    /// buffer:
    ///
    /// * **Normal mode** (`target > 50 ms`) — direct copy with i16→f32
    ///   conversion and drop/dup drift correction.  Lowest CPU, no resampler
    ///   transients.  Used for typical LAN setups (200–1200 ms buffers).
    ///
    /// * **Low-latency mode** (`target ≤ 50 ms`) — adaptive sample-rate
    ///   correction via `rubato`.  Produces smooth ±500 ppm rate adjustments
    ///   from buffer-depth feedback, the only viable approach at sub-50 ms
    ///   buffers where drop/dup artifacts become audible.
    fn fill_f32(
        &mut self,
        out: &mut [f32],
        dac_server_us: i64,
        health: &HealthState,
        fade: &mut FadeStateF32,
    ) {
        if self.is_low_latency() {
            self.fill_f32_resampled(out, dac_server_us, health, fade);
        } else {
            self.fill_f32_simple(out, dac_server_us, health, fade);
            // Drop the resampler when not in use to free its allocations.
            self.resampler = None;
        }
    }

    /// Mirror of [`fill_i16`][Self::fill_i16] with i16→f32 conversion and no resampler.
    fn fill_f32_simple(
        &mut self,
        out: &mut [f32],
        dac_server_us: i64,
        health: &HealthState,
        fade: &mut FadeStateF32,
    ) {
        let channels = self.fmt.channels as usize;
        let gap = self.hard_sync(dac_server_us, health).unwrap_or(0);
        let mut produced_frames = gap.min(out.len() / channels);
        let mut sample_pos = produced_frames * channels;
        for sample in &mut out[..sample_pos] {
            *sample = fade.drain();
        }

        while sample_pos < out.len() {
            let frame_server_us = dac_server_us + frames_to_us(produced_frames, self.fmt.rate);

            if self.current.is_none() {
                self.current = self.next_chunk(frame_server_us);
            }

            let Some(chunk) = self.current.as_mut() else {
                let is_genuine_underrun = self.buffer.is_empty();
                let remaining_frames = (out.len() - sample_pos) / channels;
                let silence_frames = self
                    .buffer
                    .next_playout_us()
                    .and_then(|next| {
                        if next > frame_server_us {
                            Some(us_to_frames(next - frame_server_us, self.fmt.rate))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(remaining_frames)
                    .clamp(1, remaining_frames);
                if is_genuine_underrun && fade.phase == FadePhase::Playing {
                    health.underrun_count.fetch_add(1, Ordering::Relaxed);
                }
                let silence_samples = silence_frames * channels;
                for s in &mut out[sample_pos..sample_pos + silence_samples] {
                    *s = fade.drain();
                }
                sample_pos += silence_samples;
                produced_frames += silence_frames;
                self.continuous = false;
                continue;
            };

            // Drop/dup drift correction (>2 ms threshold).
            let age_us = frame_server_us - chunk.current_playout_us();
            if age_us > 2_000 && chunk.remaining_samples() > channels {
                chunk.read_pos += channels;
                health.drift_drop_count.fetch_add(1, Ordering::Relaxed);
            } else if age_us < -2_000 {
                let prev_pos = chunk.read_pos.saturating_sub(channels);
                for i in 0..channels {
                    if sample_pos < out.len() {
                        out[sample_pos] = fade.feed(chunk.samples[prev_pos + i] as f32 / 32768.0);
                        sample_pos += 1;
                    }
                }
                produced_frames += 1;
                health.drift_dup_count.fetch_add(1, Ordering::Relaxed);
            }

            let remaining_output_frames = (out.len() - sample_pos) / channels;
            let chunk_frames = chunk.remaining_samples() / channels;
            let frames = remaining_output_frames.min(chunk_frames);
            let samples = frames * channels;
            for src in &chunk.samples[chunk.read_pos..chunk.read_pos + samples] {
                out[sample_pos] = fade.feed(*src as f32 / 32768.0);
                sample_pos += 1;
            }
            chunk.read_pos += samples;
            produced_frames += frames;
            self.continuous = true;

            if chunk.is_exhausted() {
                self.current = None;
            }
        }
    }

    /// Adaptive-resampling f32 path used in low-latency mode (target ≤ 50 ms).
    fn fill_f32_resampled(
        &mut self,
        out: &mut [f32],
        dac_server_us: i64,
        health: &HealthState,
        fade: &mut FadeStateF32,
    ) {
        let channels = self.fmt.channels as usize;
        let mut resampler = self
            .resampler
            .take()
            .unwrap_or_else(|| AdaptiveResampler::new(channels, self.fmt.rate));

        // Frames already inside the resampler reach the DAC before the next
        // one read from the timeline, so every comparison accounts for them.
        let mut produced_frames = 0;
        let read_us = dac_server_us + resampler.staged_us();
        if let Some(gap) = self.hard_sync(read_us, health) {
            resampler.reset();
            produced_frames = gap.min(out.len() / channels);
        }
        let mut sample_pos = produced_frames * channels;
        for sample in &mut out[..sample_pos] {
            *sample = fade.drain();
        }

        // Update the correction ratio once per callback from the phase error.
        if let Some(chunk) = self.current.as_ref() {
            resampler.update_ratio(
                dac_server_us + resampler.staged_us() - chunk.current_playout_us(),
                out.len() / channels,
            );
        }

        while sample_pos < out.len() {
            // 1. Drain the resampler output queue first.
            if let Some(s) = resampler.pop_output() {
                out[sample_pos] = fade.feed(s);
                sample_pos += 1;
                if sample_pos.is_multiple_of(channels) {
                    produced_frames += 1;
                }
                continue;
            }

            // 2. Need more input — resolve the current chunk.
            let frame_server_us = dac_server_us
                + frames_to_us(produced_frames, self.fmt.rate)
                + resampler.staged_us();

            if self.current.is_none() {
                self.current = self.next_chunk(frame_server_us);
            }

            let Some(chunk) = self.current.as_mut() else {
                let is_genuine_underrun = self.buffer.is_empty();
                let remaining_frames = (out.len() - sample_pos) / channels;
                let silence_frames = self
                    .buffer
                    .next_playout_us()
                    .and_then(|next| {
                        if next > frame_server_us {
                            Some(us_to_frames(next - frame_server_us, self.fmt.rate))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(remaining_frames)
                    .clamp(1, remaining_frames);
                if is_genuine_underrun && fade.phase == FadePhase::Playing {
                    health.underrun_count.fetch_add(1, Ordering::Relaxed);
                }
                let silence_samples = silence_frames * channels;
                for s in &mut out[sample_pos..sample_pos + silence_samples] {
                    *s = fade.drain();
                }
                sample_pos += silence_samples;
                produced_frames += silence_frames;
                self.continuous = false;
                continue;
            };

            // 3. Feed one frame.  Small errors are left to the ratio.
            if chunk.remaining_samples() >= channels {
                let start = chunk.read_pos;
                resampler.push_frame(&chunk.samples[start..start + channels]);
                chunk.read_pos += channels;
                self.continuous = true;
            }
            if chunk.remaining_samples() < channels {
                self.current = None;
            }
        }
        self.resampler = Some(resampler);
    }
}

// ── Adaptive Resampling ───────────────────────────────────────────────────────
//
// Design principles:
//
// * Uses SincFixedIn with lightweight quality parameters suited for real-time
//   drift correction, not offline high-quality resampling:
//     sinc_len=64, oversampling_factor=16  (~10× faster than the 256/128 config)
//     WindowFunction::Hann                 (fastest of the provided windows)
//     SincInterpolationType::Linear        (cheapest interpolation)
//   At 48 kHz stereo this stays well under 1 ms CPU per 10 ms block.
//
// * Feedback signal: phase error, i.e. DAC time minus the media timestamp of
//   the next frame.  Late (> 0) → ratio < 1 → fewer output frames per input
//   frame, so the media timeline is consumed faster.  Early → ratio > 1.
//   Max correction: ±500 ppm.  Imperceptible below ~1000 ppm for music.
//
// * Smoothing (τ = 2 s) prevents audible pitch wobble from short-term jitter.
//
// * Gross errors are handled by the caller, which jumps on the timeline and
//   resets this resampler.

struct AdaptiveResampler {
    resampler: SincFixedIn<f32>,
    /// Deinterleaved input accumulator: [channels][chunk_size]
    input_bufs: Vec<Vec<f32>>,
    /// How many frames are currently filled in input_bufs
    input_filled: usize,
    /// Deinterleaved output buffers allocated by rubato
    output_bufs: Vec<Vec<f32>>,
    /// Interleaved f32 output samples ready to consume
    output_pending: VecDeque<f32>,
    channels: usize,
    /// Input frames per rubato call (10 ms worth)
    chunk_size: usize,
    sample_rate: u32,
    /// EMA-smoothed resampling ratio
    rate_ema: f64,
}

impl AdaptiveResampler {
    /// Create a new resampler for `channels` channels at `sample_rate` Hz.
    fn new(channels: usize, sample_rate: u32) -> Self {
        // 10 ms processing blocks — balances latency against rubato overhead.
        let chunk_size = (sample_rate / 100) as usize;

        let params = SincInterpolationParameters {
            sinc_len: 64,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 16,
            window: WindowFunction::Hann,
        };
        // max_resample_ratio_relative is a multiplier ≥ 1.0.
        // 1.01 → ratio may deviate ±1% from the base; our ±500 ppm limit is
        // well inside that envelope.
        let resampler = SincFixedIn::new(1.0, 1.01, params, chunk_size, channels)
            .expect("rubato SincFixedIn init failed");
        let input_bufs = vec![vec![0.0f32; chunk_size]; channels];
        let output_bufs = resampler.output_buffer_allocate(true);

        Self {
            resampler,
            input_bufs,
            input_filled: 0,
            output_bufs,
            output_pending: VecDeque::with_capacity(chunk_size * channels * 4),
            channels,
            chunk_size,
            sample_rate,
            rate_ema: 1.0,
        }
    }

    /// Update the resampling ratio from the phase error (positive = late).
    ///
    /// Call once per audio callback of `callback_frames`, before pulling samples.
    fn update_ratio(&mut self, phase_error_us: i64, callback_frames: usize) {
        const MAX_CORRECTION: f64 = 500e-6;
        // Full correction from 5 ms of error.
        let correction = -(phase_error_us as f64) / 10_000_000.0;
        let target_ratio = 1.0 + correction.clamp(-MAX_CORRECTION, MAX_CORRECTION);
        // τ = 2 s regardless of the callback size.
        let elapsed_s = callback_frames as f64 / f64::from(self.sample_rate);
        let alpha = 1.0 - (-elapsed_s / 2.0).exp();
        self.rate_ema += alpha * (target_ratio - self.rate_ema);
        // `true` = gradual (ramp) transition to avoid discontinuities.
        let _ = self.resampler.set_resample_ratio(self.rate_ema, true);
    }

    /// Audio that has been read from the timeline but not yet played.
    fn staged_us(&self) -> i64 {
        let frames = self.input_filled
            + self.output_pending.len() / self.channels
            + self.resampler.output_delay();
        frames_to_us(frames, self.sample_rate)
    }

    /// Forget all audio in flight; the timeline jumped.
    fn reset(&mut self) {
        self.input_filled = 0;
        self.output_pending.clear();
        self.resampler.reset();
        self.rate_ema = 1.0;
    }

    /// Push one interleaved frame (`channels` i16 samples) into the resampler.
    ///
    /// When a full processing block (`chunk_size` frames) is ready, rubato
    /// processes it and the resulting samples become available via `pop_output`.
    fn push_frame(&mut self, frame: &[i16]) {
        debug_assert_eq!(
            frame.len(),
            self.channels,
            "frame must be exactly one frame"
        );
        for (chan, &s) in frame.iter().enumerate() {
            self.input_bufs[chan][self.input_filled] = s as f32 / 32768.0;
        }
        self.input_filled += 1;
        if self.input_filled == self.chunk_size {
            self.input_filled = 0;
            // `output_bufs` is allocated for the worst case: only the first
            // `produced` frames are valid.
            if let Ok((_, produced)) =
                self.resampler
                    .process_into_buffer(&self.input_bufs, &mut self.output_bufs, None)
            {
                for f in 0..produced {
                    for c in 0..self.channels {
                        self.output_pending.push_back(self.output_bufs[c][f]);
                    }
                }
            }
        }
    }

    /// Pull the next f32 output sample (interleaved), or `None` if not yet available.
    fn pop_output(&mut self) -> Option<f32> {
        self.output_pending.pop_front()
    }
}

impl Player {
    pub fn new(
        fmt: SampleFormat,
        device_name: Option<&str>,
        playback: Option<PlaybackHandle>,
        duck_gain: DuckGain,
    ) -> Result<Self, SoniumError> {
        let capacity = fmt.rate as usize * fmt.channels as usize * 2; // ~2 s headroom
        let ring = Arc::new(Mutex::new(VecDeque::<i16>::with_capacity(capacity)));
        let health = Arc::new(HealthState::default());
        let max_samples = Arc::new(AtomicUsize::new(capacity));
        let latest_output_latency_us = playback
            .as_ref()
            .map(|p| p.latest_output_latency_us.clone())
            .unwrap_or_else(|| Arc::new(AtomicI64::new(0)));

        // init_tx/rx: audio thread reports success or failure back to Player::new.
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(0);
        // keepalive: while Player holds park_tx, the audio thread keeps running.
        let (park_tx, park_rx) = mpsc::sync_channel::<()>(0);

        let device_owned = device_name.map(String::from);
        let audio_state = AudioState {
            ring: ring.clone(),
            health: health.clone(),
            playback: playback.clone(),
            latest_output_latency_us: latest_output_latency_us.clone(),
            duck_gain,
            watch: Arc::default(),
        };
        thread::Builder::new()
            .name("sonium-audio".into())
            .spawn(move || audio_thread(audio_state, fmt, device_owned, init_tx, park_rx))
            .map_err(|e| SoniumError::Audio(format!("spawn: {e}")))?;

        init_rx
            .recv()
            .map_err(|_| SoniumError::Audio("audio thread died before init".into()))?
            .map_err(SoniumError::Audio)?;

        info!(
            rate = fmt.rate,
            channels = fmt.channels,
            "Audio output opened"
        );
        Ok(Self {
            ring,
            fmt,
            health,
            max_samples,
            playback,
            latest_output_latency_us,
            _keepalive: park_tx,
        })
    }

    pub fn set_buffer_limit_ms(&mut self, ms: i32) {
        let ms = ms.clamp(80, 10_000) as usize;
        let samples = self.fmt.rate as usize * self.fmt.channels as usize * ms / 1000;
        self.max_samples.store(samples.max(1), Ordering::Relaxed);
    }

    pub fn buffered_us(&self) -> i64 {
        if self.playback.is_some() {
            return self.latest_output_latency_us.load(Ordering::Relaxed);
        }
        let ring = self.ring.lock().unwrap();
        let frames = ring.len() / self.fmt.channels as usize;
        (frames as f64 / self.fmt.rate as f64 * 1_000_000.0) as i64
    }

    /// Push interleaved i16 PCM samples into the ring buffer.
    pub fn write(&mut self, samples: &[i16]) -> Result<(), SoniumError> {
        let mut ring = self.ring.lock().unwrap();
        // Keep the newest scheduled audio if the output callback falls behind.
        let max = self.max_samples.load(Ordering::Relaxed);
        if ring.len() + samples.len() > max {
            let overflow = ring.len() + samples.len() - max;
            for _ in 0..overflow {
                let _ = ring.pop_front();
            }
            warn!(
                drop = overflow,
                "Ring buffer full — dropping oldest samples"
            );
            self.health.overrun_count.fetch_add(1, Ordering::Relaxed);
        }
        ring.extend(samples.iter().copied());
        debug!(buffered = ring.len(), "Player::write");
        Ok(())
    }

    #[allow(dead_code)]
    pub fn sample_format(&self) -> SampleFormat {
        self.fmt
    }

    /// Return and reset health metrics.
    pub fn take_health(&self) -> PlayerHealth {
        let (_p50, _p95, p99) = self
            .health
            .callback_duration_tracker
            .lock()
            .map(|t| t.percentiles())
            .unwrap_or((0, 0, 0));
        let output_latency_us = self.latest_output_latency_us.load(Ordering::Relaxed);
        PlayerHealth {
            underrun_count: self.health.underrun_count.swap(0, Ordering::Relaxed),
            overrun_count: self.health.overrun_count.swap(0, Ordering::Relaxed),
            callback_starvation_count: self
                .health
                .callback_starvation_count
                .swap(0, Ordering::Relaxed),
            audio_callback_xrun_count: self
                .health
                .audio_callback_xrun_count
                .swap(0, Ordering::Relaxed),
            drift_drop_count: self.health.drift_drop_count.swap(0, Ordering::Relaxed),
            drift_dup_count: self.health.drift_dup_count.swap(0, Ordering::Relaxed),
            callback_duration_p99_us: p99,
            output_latency_us: output_latency_us.max(0).min(u32::MAX as i64) as u32,
        }
    }
}

/// How often the audio thread checks that its output stream still works.
const STREAM_CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// Errors logged in a row before the rest are silenced and slowed down.
const LOGGED_STREAM_ERRORS: u32 = 3;

/// Detects an output stream that has stopped working.
///
/// Not every backend reports `DeviceNotAvailable`: ALSA keeps repeating a
/// generic error, others report one and end their thread.  Both look the same
/// from here, errors with no audio callback after them.
#[derive(Default)]
struct StreamWatch {
    disconnected: AtomicBool,
    errors_since_data: AtomicU32,
    failed_checks: AtomicU32,
}

impl StreamWatch {
    fn on_data(&self) {
        self.errors_since_data.store(0, Ordering::Relaxed);
    }

    /// Returns the number of errors since the last audio callback.
    fn on_error(&self, err: &cpal::StreamError) -> u32 {
        if matches!(err, cpal::StreamError::DeviceNotAvailable) {
            self.disconnected.store(true, Ordering::Relaxed);
        }
        self.errors_since_data
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    }

    /// Called every [`STREAM_CHECK_INTERVAL`].
    fn is_lost(&self) -> bool {
        if self.disconnected.load(Ordering::Relaxed) {
            return true;
        }
        if self.errors_since_data.load(Ordering::Relaxed) == 0 {
            self.failed_checks.store(0, Ordering::Relaxed);
            return false;
        }
        self.failed_checks.fetch_add(1, Ordering::Relaxed) >= 1
    }
}

fn on_stream_error(err: cpal::StreamError, health: &HealthState, watch: &StreamWatch) {
    health
        .audio_callback_xrun_count
        .fetch_add(1, Ordering::Relaxed);
    if watch.on_error(&err) <= LOGGED_STREAM_ERRORS {
        warn!("CPAL stream error: {err}");
    } else {
        // A dead ALSA device fails every poll immediately.  Do not let the
        // backend thread spin until the stream is closed.
        thread::sleep(Duration::from_millis(5));
    }
}

fn audio_thread(
    audio_state: AudioState,
    fmt: SampleFormat,
    device_name: Option<String>,
    init_tx: SyncSender<Result<(), String>>,
    park_rx: Receiver<()>,
) {
    if let Err(e) =
        thread_priority::set_current_thread_priority(thread_priority::ThreadPriority::Max)
    {
        warn!("Failed to set audio thread priority: {e:?}");
    } else {
        info!("Audio thread priority elevated to Max");
    }

    // Once the requested device has been found, recovery waits for that same
    // device instead of moving the audio to whatever is the default.
    let mut audio_state = audio_state;
    let require_match = device_name
        .as_deref()
        .is_some_and(|name| find_device(&cpal::default_host(), name).is_some());

    // ── Initial open ──────────────────────────────────────────────────────
    let stream = match try_open_stream(audio_state.clone(), fmt, device_name.as_deref(), false) {
        Ok(s) => {
            let _ = init_tx.send(Ok(()));
            s
        }
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    // ── Main loop: park + hotplug recovery ────────────────────────────────
    //
    // We hold the stream alive until the Player is dropped, which disconnects
    // `park_rx`.  If the stream dies (device disconnected) we close it and
    // retry with backoff until the device is back.
    let mut current_stream = Some(stream);
    let mut backoff = Duration::from_millis(100);
    let max_backoff = Duration::from_secs(5);

    loop {
        let wait = if current_stream.is_some() {
            STREAM_CHECK_INTERVAL
        } else {
            backoff
        };
        match park_rx.recv_timeout(wait) {
            // Player dropped — exit
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                info!("Audio thread: Player dropped — exiting");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if current_stream.is_some() => {
                if audio_state.watch.is_lost() {
                    warn!("Audio device lost — waiting for it to come back");
                    current_stream = None;
                    backoff = Duration::from_millis(100);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                audio_state.watch = Arc::default();
                match try_open_stream(
                    audio_state.clone(),
                    fmt,
                    device_name.as_deref(),
                    require_match,
                ) {
                    Ok(s) => {
                        info!("Audio device recovered — stream re-opened");
                        current_stream = Some(s);

                        // Flush stale samples that accumulated during downtime.
                        // Timestamped playback skips them by itself.
                        if let Ok(mut r) = audio_state.ring.lock() {
                            let stale = r.len();
                            r.clear();
                            if stale > 0 {
                                info!(flushed = stale, "Cleared stale samples after recovery");
                            }
                        }
                    }
                    Err(e) => {
                        debug!(backoff_ms = backoff.as_millis(), "Device retry failed: {e}");
                        backoff = (backoff * 2).min(max_backoff);
                    }
                }
            }
            // Unexpected message (shouldn't happen but handle gracefully)
            Ok(()) => {}
        }
    }
}

/// First output device whose name contains `name`, ignoring case.
fn find_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    let needle = name.to_lowercase();
    host.output_devices().ok()?.find(|dev| {
        dev.name()
            .is_ok_and(|dev_name| dev_name.to_lowercase().contains(&needle))
    })
}

/// Select an output device by name (case-insensitive substring match).
/// Falls back to the default device if no name is given, or if no device
/// matches and `require_match` is false.
fn select_device(
    host: &cpal::Host,
    requested: Option<&str>,
    require_match: bool,
) -> Result<cpal::Device, String> {
    if let Some(name) = requested {
        if let Some(dev) = find_device(host, name) {
            info!(device = %dev.name().unwrap_or_default(), requested = %name, "Matched audio device");
            return Ok(dev);
        }
        if require_match {
            return Err(format!("device \"{name}\" is not connected"));
        }
        warn!(requested = %name, "No device matched — falling back to default");
    }

    host.default_output_device()
        .ok_or_else(|| "no default audio output device".to_owned())
}

fn try_open_stream(
    audio_state: AudioState,
    fmt: SampleFormat,
    device_name: Option<&str>,
    require_match: bool,
) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = select_device(&host, device_name, require_match)?;

    info!(device = %device.name().unwrap_or_default(), "Audio device selected");

    let supported = device
        .default_output_config()
        .map_err(|e| format!("default_output_config: {e}"))?;

    // Keep the local backend cadence short while the network jitter buffer
    // remains the latency authority.
    let fixed_frames = (fmt.rate / 25).max(256);
    let fixed_config = cpal::StreamConfig {
        channels: fmt.channels as cpal::ChannelCount,
        sample_rate: cpal::SampleRate(fmt.rate),
        buffer_size: cpal::BufferSize::Fixed(fixed_frames),
    };
    let default_config = cpal::StreamConfig {
        channels: fmt.channels as cpal::ChannelCount,
        sample_rate: cpal::SampleRate(fmt.rate),
        buffer_size: cpal::BufferSize::Default,
    };

    // ~2 ms fade at the stream's sample rate (per channel).
    let fade_samples = (fmt.rate as usize * fmt.channels as usize * 2) / 1000;
    let stream = build_stream_for_format(
        &device,
        supported.sample_format(),
        &fixed_config,
        audio_state.clone(),
        fade_samples,
    )
    .or_else(|e| {
        warn!(
            buffer_frames = fixed_frames,
            "Fixed audio callback buffer unavailable ({e}); falling back to device default"
        );
        build_stream_for_format(
            &device,
            supported.sample_format(),
            &default_config,
            audio_state.clone(),
            fade_samples,
        )
    })
    .map_err(|e| format!("build_output_stream: {e}"))?;

    stream.play().map_err(|e| format!("stream.play: {e}"))?;
    Ok(stream)
}

fn build_stream_for_format(
    device: &cpal::Device,
    sample_format: cpal::SampleFormat,
    config: &cpal::StreamConfig,
    audio_state: AudioState,
    fade_samples: usize,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    match sample_format {
        cpal::SampleFormat::I16 => {
            let mut fade = FadeState::new(fade_samples);
            let mut timing = CallbackTiming::new(config.channels, config.sample_rate.0);
            let data_health = audio_state.health.clone();
            let err_health = audio_state.health.clone();
            let data_watch = audio_state.watch.clone();
            let err_watch = audio_state.watch.clone();
            let ring = audio_state.ring.clone();
            let playback = audio_state.playback.clone();
            let latest_output_latency_us = audio_state.latest_output_latency_us.clone();
            let duck_gain = audio_state.duck_gain.clone();
            device.build_output_stream(
                config,
                move |data: &mut [i16], info: &cpal::OutputCallbackInfo| {
                    data_watch.on_data();
                    let started = timing.observe(data.len(), &data_health);
                    let _dur_guard = CallbackDurationGuard::new(&data_health, started);
                    if let Some(latency_us) = output_latency_us(info) {
                        latest_output_latency_us.store(latency_us, Ordering::Relaxed);
                    }
                    if let Some(playback) = playback.as_ref() {
                        let (drops, dups) = playback.take_drift_metrics();
                        data_health
                            .drift_drop_count
                            .fetch_add(drops, Ordering::Relaxed);
                        data_health
                            .drift_dup_count
                            .fetch_add(dups, Ordering::Relaxed);
                        playback.fill_i16(data, info, &data_health, &mut fade);
                    } else {
                        let mut ring = ring.lock().unwrap();
                        for sample in data.iter_mut() {
                            if let Some(s) = ring.pop_front() {
                                *sample = fade.feed(s);
                            } else {
                                if fade.phase == FadePhase::Playing {
                                    data_health.underrun_count.fetch_add(1, Ordering::Relaxed);
                                }
                                *sample = fade.drain();
                            }
                        }
                    }
                    apply_duck_i16(data, duck_gain.load());
                },
                move |err| on_stream_error(err, &err_health, &err_watch),
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let mut fade = FadeState::new(fade_samples);
            let mut timing = CallbackTiming::new(config.channels, config.sample_rate.0);
            let data_health = audio_state.health.clone();
            let err_health = audio_state.health.clone();
            let data_watch = audio_state.watch.clone();
            let err_watch = audio_state.watch.clone();
            let ring = audio_state.ring.clone();
            let playback = audio_state.playback.clone();
            let latest_output_latency_us = audio_state.latest_output_latency_us.clone();
            let duck_gain = audio_state.duck_gain.clone();
            let mut scratch = Vec::<i16>::new();
            device.build_output_stream(
                config,
                move |data: &mut [u16], info: &cpal::OutputCallbackInfo| {
                    data_watch.on_data();
                    let started = timing.observe(data.len(), &data_health);
                    let _dur_guard = CallbackDurationGuard::new(&data_health, started);
                    if let Some(latency_us) = output_latency_us(info) {
                        latest_output_latency_us.store(latency_us, Ordering::Relaxed);
                    }
                    if let Some(playback) = playback.as_ref() {
                        let (drops, dups) = playback.take_drift_metrics();
                        data_health
                            .drift_drop_count
                            .fetch_add(drops, Ordering::Relaxed);
                        data_health
                            .drift_dup_count
                            .fetch_add(dups, Ordering::Relaxed);
                        scratch.resize(data.len(), 0);
                        playback.fill_i16(&mut scratch, info, &data_health, &mut fade);
                        apply_duck_i16(&mut scratch, duck_gain.load());
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            *dst = (*src as i32 + 32768) as u16;
                        }
                        return;
                    }
                    let gain = duck_gain.load();
                    let mut ring = ring.lock().unwrap();
                    for sample in data.iter_mut() {
                        let mut s16 = if let Some(s) = ring.pop_front() {
                            fade.feed(s)
                        } else {
                            if fade.phase == FadePhase::Playing {
                                data_health.underrun_count.fetch_add(1, Ordering::Relaxed);
                            }
                            fade.drain()
                        };
                        s16 = scale_i16(s16, gain);
                        *sample = (s16 as i32 + 32768) as u16;
                    }
                },
                move |err| on_stream_error(err, &err_health, &err_watch),
                None,
            )
        }
        cpal::SampleFormat::F32 => {
            let mut fade = FadeStateF32::new(fade_samples);
            let mut timing = CallbackTiming::new(config.channels, config.sample_rate.0);
            let data_health = audio_state.health.clone();
            let err_health = audio_state.health.clone();
            let data_watch = audio_state.watch.clone();
            let err_watch = audio_state.watch.clone();
            let ring = audio_state.ring.clone();
            let playback = audio_state.playback.clone();
            let latest_output_latency_us = audio_state.latest_output_latency_us.clone();
            let duck_gain = audio_state.duck_gain.clone();
            device.build_output_stream(
                config,
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    data_watch.on_data();
                    let started = timing.observe(data.len(), &data_health);
                    let _dur_guard = CallbackDurationGuard::new(&data_health, started);
                    if let Some(latency_us) = output_latency_us(info) {
                        latest_output_latency_us.store(latency_us, Ordering::Relaxed);
                    }
                    if let Some(playback) = playback.as_ref() {
                        let (drops, dups) = playback.take_drift_metrics();
                        data_health
                            .drift_drop_count
                            .fetch_add(drops, Ordering::Relaxed);
                        data_health
                            .drift_dup_count
                            .fetch_add(dups, Ordering::Relaxed);
                        playback.fill_f32(data, info, &data_health, &mut fade);
                    } else {
                        let mut ring = ring.lock().unwrap();
                        for sample in data.iter_mut() {
                            if let Some(s) = ring.pop_front() {
                                *sample = fade.feed(s as f32 / 32768.0);
                            } else {
                                if fade.phase == FadePhase::Playing {
                                    data_health.underrun_count.fetch_add(1, Ordering::Relaxed);
                                }
                                *sample = fade.drain();
                            }
                        }
                    }
                    apply_duck_f32(data, duck_gain.load());
                },
                move |err| on_stream_error(err, &err_health, &err_watch),
                None,
            )
        }
        _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
    }
}

#[inline]
fn scale_i16(sample: i16, gain: f32) -> i16 {
    (sample as f32 * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

#[inline]
fn apply_duck_i16(samples: &mut [i16], gain: f32) {
    if gain >= 1.0 {
        return;
    }
    for sample in samples {
        *sample = scale_i16(*sample, gain);
    }
}

#[inline]
fn apply_duck_f32(samples: &mut [f32], gain: f32) {
    if gain >= 1.0 {
        return;
    }
    for sample in samples {
        *sample *= gain;
    }
}

fn output_latency_us(info: &cpal::OutputCallbackInfo) -> Option<i64> {
    let ts = info.timestamp();
    ts.playback
        .duration_since(&ts.callback)
        .map(|duration| duration.as_micros().min(i64::MAX as u128) as i64)
}

fn frames_to_us(frames: usize, sample_rate: u32) -> i64 {
    ((frames as u128) * 1_000_000u128 / u128::from(sample_rate.max(1))).min(i64::MAX as u128) as i64
}

fn us_to_frames(us: i64, sample_rate: u32) -> usize {
    if us <= 0 {
        return 0;
    }
    ((us as u128) * u128::from(sample_rate.max(1)) / 1_000_000u128).min(usize::MAX as u128) as usize
}

struct CallbackTiming {
    channels: usize,
    sample_rate: u32,
    last_started: Option<Instant>,
}

impl CallbackTiming {
    fn new(channels: cpal::ChannelCount, sample_rate: u32) -> Self {
        Self {
            channels: usize::from(channels).max(1),
            sample_rate: sample_rate.max(1),
            last_started: None,
        }
    }

    /// Record arrival gap (last callback start → this one) and return the
    /// `Instant` that should be passed to [`record_duration`] when the callback
    /// finishes its work.
    fn observe(&mut self, sample_count: usize, health: &HealthState) -> Instant {
        let now = Instant::now();
        if let Some(last_started) = self.last_started {
            let elapsed = now.saturating_duration_since(last_started);
            let expected = self.expected_duration(sample_count);
            let threshold = expected
                .checked_mul(3)
                .unwrap_or_else(|| Duration::from_secs(1))
                .max(Duration::from_millis(50));

            if elapsed > threshold {
                health
                    .callback_starvation_count
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        self.last_started = Some(now);
        now
    }

    fn expected_duration(&self, sample_count: usize) -> Duration {
        let frames = sample_count / self.channels;
        let micros = ((frames as u128) * 1_000_000u128 / u128::from(self.sample_rate)).max(1);
        Duration::from_micros(micros.min(u128::from(u64::MAX)) as u64)
    }
}

/// RAII helper: records callback duration on drop regardless of which `return`
/// path the callback takes. Best-effort: skips recording if the tracker mutex
/// is contended (real-time-safe).
struct CallbackDurationGuard<'a> {
    health: &'a HealthState,
    started: Instant,
}

impl<'a> CallbackDurationGuard<'a> {
    fn new(health: &'a HealthState, started: Instant) -> Self {
        Self { health, started }
    }
}

impl Drop for CallbackDurationGuard<'_> {
    fn drop(&mut self) {
        let elapsed_us = self.started.elapsed().as_micros().min(u32::MAX as u128) as i64;
        if let Ok(mut tracker) = self.health.callback_duration_tracker.try_lock() {
            tracker.record(elapsed_us);
        }
    }
}

// ── Crossfade state machine ──────────────────────────────────────────────────

/// Smooth crossfade for underrun recovery.
///
/// States:
/// - **Playing** — data flows, `feed()` returns samples directly.
/// - **FadingOut** — buffer ran dry; `drain()` ramps the last known sample
///   value linearly to zero over `fade_len` samples.
/// - **Silent** — fully faded out; `drain()` returns 0.
/// - **FadingIn** — new data arrived after silence; `feed()` ramps from 0
///   back to full amplitude over `fade_len` samples.
struct FadeState {
    phase: FadePhase,
    fade_len: usize,
    fade_pos: usize,
    /// Last sample value, used as the starting point for fade-out.
    last_val: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FadePhase {
    Playing,
    FadingOut,
    Silent,
    FadingIn,
}

impl FadeState {
    fn new(fade_len: usize) -> Self {
        Self {
            phase: FadePhase::Playing,
            fade_len: fade_len.max(1),
            fade_pos: 0,
            last_val: 0,
        }
    }

    /// Called when a real sample is available from the ring buffer.
    #[inline]
    fn feed(&mut self, sample: i16) -> i16 {
        match self.phase {
            FadePhase::Silent | FadePhase::FadingOut => {
                // Data arrived after underrun — fade back in.
                self.phase = FadePhase::FadingIn;
                self.fade_pos = 0;
                self.apply_fade_in(sample)
            }
            FadePhase::FadingIn => self.apply_fade_in(sample),
            FadePhase::Playing => {
                self.last_val = sample;
                sample
            }
        }
    }

    /// Called when the ring buffer is empty (underrun).
    #[inline]
    fn drain(&mut self) -> i16 {
        match self.phase {
            FadePhase::Playing => {
                // Start fading out from the last known value.
                self.phase = FadePhase::FadingOut;
                self.fade_pos = 0;
                self.apply_fade_out()
            }
            FadePhase::FadingOut => self.apply_fade_out(),
            FadePhase::FadingIn | FadePhase::Silent => {
                self.phase = FadePhase::Silent;
                0
            }
        }
    }

    #[inline]
    fn apply_fade_out(&mut self) -> i16 {
        if self.fade_pos >= self.fade_len {
            self.phase = FadePhase::Silent;
            self.last_val = 0;
            return 0;
        }
        let gain = (self.fade_len - self.fade_pos) as f32 / self.fade_len as f32;
        self.fade_pos += 1;
        (self.last_val as f32 * gain) as i16
    }

    #[inline]
    fn apply_fade_in(&mut self, sample: i16) -> i16 {
        if self.fade_pos >= self.fade_len {
            self.phase = FadePhase::Playing;
            self.last_val = sample;
            return sample;
        }
        let gain = self.fade_pos as f32 / self.fade_len as f32;
        self.fade_pos += 1;
        self.last_val = sample;
        (sample as f32 * gain) as i16
    }
}

struct FadeStateF32 {
    phase: FadePhase,
    fade_len: usize,
    fade_pos: usize,
    last_val: f32,
}

impl FadeStateF32 {
    fn new(fade_len: usize) -> Self {
        Self {
            phase: FadePhase::Playing,
            fade_len: fade_len.max(1),
            fade_pos: 0,
            last_val: 0.0,
        }
    }

    #[inline]
    fn feed(&mut self, sample: f32) -> f32 {
        match self.phase {
            FadePhase::Silent | FadePhase::FadingOut => {
                self.phase = FadePhase::FadingIn;
                self.fade_pos = 0;
                self.apply_fade_in(sample)
            }
            FadePhase::FadingIn => self.apply_fade_in(sample),
            FadePhase::Playing => {
                self.last_val = sample;
                sample
            }
        }
    }

    #[inline]
    fn drain(&mut self) -> f32 {
        match self.phase {
            FadePhase::Playing => {
                self.phase = FadePhase::FadingOut;
                self.fade_pos = 0;
                self.apply_fade_out()
            }
            FadePhase::FadingOut => self.apply_fade_out(),
            FadePhase::FadingIn | FadePhase::Silent => {
                self.phase = FadePhase::Silent;
                0.0
            }
        }
    }

    #[inline]
    fn apply_fade_out(&mut self) -> f32 {
        if self.fade_pos >= self.fade_len {
            self.phase = FadePhase::Silent;
            self.last_val = 0.0;
            return 0.0;
        }
        let gain = (self.fade_len - self.fade_pos) as f32 / self.fade_len as f32;
        self.fade_pos += 1;
        self.last_val * gain
    }

    #[inline]
    fn apply_fade_in(&mut self, sample: f32) -> f32 {
        if self.fade_pos >= self.fade_len {
            self.phase = FadePhase::Playing;
            self.last_val = sample;
            return sample;
        }
        let gain = self.fade_pos as f32 / self.fade_len as f32;
        self.fade_pos += 1;
        self.last_val = sample;
        sample * gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_1khz() -> SampleFormat {
        SampleFormat::new(1_000, 16, 1)
    }

    #[test]
    fn callback_duck_gain_scales_all_samples_from_one_precomputed_scalar() {
        let mut i16_samples = [20_000, -20_000, i16::MAX, i16::MIN];
        apply_duck_i16(&mut i16_samples, 0.25);
        assert_eq!(i16_samples, [5_000, -5_000, 8_191, -8_192]);

        let mut f32_samples = [1.0, -1.0, 0.5, -0.5];
        apply_duck_f32(&mut f32_samples, 0.25);
        assert_eq!(f32_samples, [0.25, -0.25, 0.125, -0.125]);
    }

    #[test]
    fn callback_timeline_waits_until_chunk_is_due() {
        let fmt = mono_1khz();
        let mut timeline = PlaybackTimeline::new(fmt);
        let health = HealthState::default();
        let mut fade = FadeState::new(1);

        timeline
            .buffer
            .push(PcmChunk::new(10_000, vec![1, 2, 3, 4, 5], fmt), 0);

        let mut early = [99i16; 5];
        timeline.fill_i16(&mut early, 0, &health, &mut fade);

        assert_eq!(early, [0, 0, 0, 0, 0]);
        assert_eq!(timeline.buffer.buffer_depth_us(), 5_000);
        // Chunk is scheduled for the future — this is a wait, not an underrun.
        assert_eq!(health.underrun_count.load(Ordering::Relaxed), 0);

        let mut due = [0i16; 5];
        let mut fade = FadeState::new(1);
        timeline.fill_i16(&mut due, 10_000, &health, &mut fade);

        assert_eq!(due, [1, 2, 3, 4, 5]);
        assert!(timeline.current.is_none());
    }

    #[test]
    fn callback_timeline_counts_underrun_when_buffer_empty() {
        let fmt = mono_1khz();
        let mut timeline = PlaybackTimeline::new(fmt);
        let health = HealthState::default();
        let mut fade = FadeState::new(1);

        let mut out = [0i16; 5];
        timeline.fill_i16(&mut out, 0, &health, &mut fade);

        assert_eq!(health.underrun_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn callback_timeline_inserts_partial_silence_before_due_chunk() {
        let fmt = mono_1khz();
        let mut timeline = PlaybackTimeline::new(fmt);
        let health = HealthState::default();
        let mut fade = FadeState::new(1);

        timeline
            .buffer
            .push(PcmChunk::new(3_000, vec![7, 8, 9], fmt), 0);

        let mut out = [0i16; 6];
        timeline.fill_i16(&mut out, 0, &health, &mut fade);

        assert_eq!(out[0..3], [0, 0, 0]);
        assert_ne!(out[3..6], [0, 0, 0]);
        assert!(timeline.current.is_none());
    }
}

/// Virtual-clock simulations of the DAC callback against a server timeline.
#[cfg(test)]
mod drift_simulation {
    use super::*;

    const RATE: u32 = 48_000;
    const FRAMES: usize = 480; // 10 ms callbacks and chunks

    struct Sim {
        ppm: f64,
        jitter_us: i64,
        buffer_ms: i32,
        /// (callback, µs): the client falls this far behind at that callback.
        jump: Option<(usize, i64)>,
        /// (chunk, µs): from this chunk on everything is scheduled this much later.
        shift: Option<(usize, i64)>,
        use_f32: bool,
    }

    impl Default for Sim {
        fn default() -> Self {
            Self {
                ppm: 0.0,
                jitter_us: 0,
                buffer_ms: 200,
                jump: None,
                shift: None,
                use_f32: true,
            }
        }
    }

    struct Outcome {
        /// Left channel, normalised.
        out: Vec<f32>,
        /// Head of the media timeline minus DAC time at the end of each callback.
        phase_us: Vec<i64>,
    }

    impl Sim {
        fn run(&self, secs: usize, signal: impl Fn(usize) -> i16) -> Outcome {
            let fmt = SampleFormat::new(RATE, 16, 2);
            let mut t = PlaybackTimeline::new(fmt);
            t.set_target_buffer_ms(self.buffer_ms);
            let health = HealthState::default();
            let mut fade_f32 = FadeStateF32::new(192);
            let mut fade_i16 = FadeState::new(192);
            let ahead = self.buffer_ms as usize / 10;
            let (mut next, mut seed) = (0usize, 12_345u64);
            let mut outcome = Outcome {
                out: vec![],
                phase_us: vec![],
            };
            for cb in 0..secs * 100 {
                let mut dac = (cb as f64 * 10_000.0 * (1.0 + self.ppm / 1e6)) as i64;
                if let Some((at, us)) = self.jump {
                    dac += if cb >= at { us } else { 0 };
                }
                while (next as i64) * 10_000 < dac + ahead as i64 * 10_000 {
                    let pcm = (0..FRAMES)
                        .flat_map(|f| [signal(next * FRAMES + f); 2])
                        .collect();
                    let shift_us = match self.shift {
                        Some((at, us)) if next >= at => us,
                        _ => 0,
                    };
                    let playout_us = next as i64 * 10_000 + shift_us;
                    t.buffer.push(PcmChunk::new(playout_us, pcm, fmt), dac);
                    next += 1;
                }
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let jitter = match self.jitter_us {
                    0 => 0,
                    j => (seed >> 33) as i64 % (2 * j) - j,
                };
                if self.use_f32 {
                    let mut out = vec![0f32; FRAMES * 2];
                    t.fill_f32(&mut out, dac + jitter, &health, &mut fade_f32);
                    outcome.out.extend(out.iter().step_by(2));
                } else {
                    let mut out = vec![0i16; FRAMES * 2];
                    t.fill_i16(&mut out, dac + jitter, &health, &mut fade_i16);
                    outcome
                        .out
                        .extend(out.iter().step_by(2).map(|s| *s as f32 / 32768.0));
                }
                let head = t
                    .current
                    .as_ref()
                    .map(|c| c.current_playout_us())
                    .or_else(|| t.buffer.next_playout_us());
                outcome
                    .phase_us
                    .push(head.map_or(0, |h| h - (dac + 10_000)));
            }
            outcome
        }
    }

    /// Times a constant 0.305 signal falls under 0.2 after start-up.
    fn dropouts(out: &[f32]) -> usize {
        out[RATE as usize / 5..]
            .windows(2)
            .filter(|w| w[0] >= 0.2 && w[1] < 0.2)
            .count()
    }

    #[test]
    fn dac_clock_drift_causes_no_dropouts_f32() {
        check_drift(true);
    }

    #[test]
    fn dac_clock_drift_causes_no_dropouts_i16() {
        check_drift(false);
    }

    fn check_drift(use_f32: bool) {
        for (jitter_us, ppm) in [
            (0, -20.0),
            (0, -50.0),
            (0, 50.0),
            (500, -50.0),
            (1_000, -50.0),
            (1_000, 50.0),
        ] {
            let sim = Sim {
                ppm,
                jitter_us,
                use_f32,
                ..Sim::default()
            };
            let result = sim.run(60, |_| 10_000);
            assert_eq!(
                dropouts(&result.out),
                0,
                "f32={use_f32} jitter={jitter_us} ppm={ppm}"
            );
            let worst = result.phase_us.iter().map(|p| p.abs()).max().unwrap();
            assert!(
                worst < 4_000,
                "f32={use_f32} jitter={jitter_us} ppm={ppm}: {worst} us out of sync"
            );
        }
    }

    #[test]
    fn falling_behind_is_corrected_at_once() {
        for use_f32 in [true, false] {
            let sim = Sim {
                jump: Some((500, 150_000)),
                use_f32,
                ..Sim::default()
            };
            let result = sim.run(10, |_| 10_000);
            let after = result.phase_us[510..].iter().map(|p| p.abs()).max();
            assert!(
                after.unwrap() < 4_000,
                "f32={use_f32}: still {after:?} us off 100 ms after the jump"
            );
            assert!(dropouts(&result.out) <= 1, "one faded cut at most");
        }
    }

    /// The latency of a client, the buffer of the stream or speaker processing changed by a few
    /// milliseconds. Whoever keeps a part of that difference is out of sync for good.
    #[test]
    fn a_small_change_of_the_schedule_is_followed_exactly() {
        let signal = |f: usize| (f * 7 % 20_000) as i16 + 1;
        for use_f32 in [true, false] {
            for shift_ms in [-8, -5, -1, 1, 6, 9, 15] {
                let sim = Sim {
                    shift: Some((100, shift_ms * 1_000)),
                    use_f32,
                    ..Sim::default()
                };
                let result = sim.run(3, signal);
                let frame = 2 * RATE as usize;
                let at = (frame as i64 - shift_ms * 48) as usize;
                let heard = (result.out[frame] * 32_768.0).round() as i16;
                assert_eq!(heard, signal(at), "f32={use_f32} {shift_ms} ms");
                // Everything before the change is still heard, except what there is no time for.
                let gap = result.out[RATE as usize / 5..]
                    .iter()
                    .filter(|x| **x == 0.0)
                    .count() as i64;
                assert!(gap <= shift_ms.max(0) * 48, "{gap} frames of silence");
            }
        }
    }

    #[test]
    fn low_latency_mode_plays_the_signal_unaltered() {
        let sim = Sim {
            buffer_ms: 40,
            ..Sim::default()
        };
        let tone = |f: usize| {
            ((f as f64 * 1_000.0 * std::f64::consts::TAU / RATE as f64).sin() * 10_000.0) as i16
        };
        let result = sim.run(10, tone);
        let settled = &result.out[RATE as usize..];
        let cycles = settled
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        assert!(
            (8_990..=9_010).contains(&cycles),
            "1 kHz for 9 s should give ~9000 cycles, got {cycles}"
        );
        // A clean 1 kHz tone at this level never moves more than 0.04 per frame.
        let step = settled
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(step < 0.05, "discontinuity of {step}");
    }

    #[test]
    fn low_latency_mode_follows_dac_drift() {
        for ppm in [-300.0, 300.0] {
            let sim = Sim {
                buffer_ms: 40,
                ppm,
                ..Sim::default()
            };
            // Uncorrected, 20 s at 300 ppm would drift 6 ms.
            let result = sim.run(20, |_| 10_000);
            assert_eq!(dropouts(&result.out), 0, "ppm={ppm}");
        }
    }
}

#[cfg(test)]
mod stream_watch_tests {
    use super::*;

    fn backend_error() -> cpal::StreamError {
        cpal::BackendSpecificError {
            description: "`alsa::poll()` returned POLLERR".into(),
        }
        .into()
    }

    #[test]
    fn a_disconnected_device_is_lost_at_once() {
        let watch = StreamWatch::default();
        assert!(!watch.is_lost());
        watch.on_error(&cpal::StreamError::DeviceNotAvailable);
        assert!(watch.is_lost());
    }

    #[test]
    fn errors_without_any_audio_in_between_mean_the_stream_is_dead() {
        let watch = StreamWatch::default();
        watch.on_data();
        watch.on_error(&backend_error());
        assert!(!watch.is_lost(), "one check is not enough");
        assert!(watch.is_lost());
    }

    #[test]
    fn an_xrun_the_backend_recovers_from_is_not_a_loss() {
        let watch = StreamWatch::default();
        for _ in 0..10 {
            watch.on_error(&backend_error());
            assert!(!watch.is_lost());
            watch.on_data();
            assert!(!watch.is_lost());
        }
    }
}
