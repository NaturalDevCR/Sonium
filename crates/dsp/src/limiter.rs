//! Look-ahead true-peak limiter.
//!
//! Peaks between samples are found by 4x oversampling. The gain each peak needs is held for the
//! whole look-ahead window and then averaged over that same window, so the gain curve is smooth and
//! has always reached the required value by the time the peak leaves the delay line.

use std::f64::consts::PI;

use crate::settings::LimiterSettings;
use crate::{db_to_gain, gain_to_db, Ramp};

const LOOK_AHEAD_SECS: f32 = 0.005;
const PHASES: usize = 4;
const TAPS: usize = 16;
/// The interpolator sees peaks this many samples late.
const FIR_DELAY: usize = TAPS / 2;
/// Covers what 4x oversampling can still miss between its own points.
const MARGIN_DB: f32 = 0.15;

#[derive(Clone, Debug)]
pub(crate) struct Limiter {
    rate: f32,
    wet: Ramp,
    // Keep the dry path sample-aligned across switches and preset crossfades.
    dry: Vec<[f32; 2]>,
    drive: Ramp,
    ceiling: f32,
    release: f32,

    fir: [[f32; TAPS]; PHASES - 1],
    history: [[f32; TAPS * 2]; 2],
    history_pos: usize,
    last_peak: f32,

    /// Sliding minimum: a queue of (time, gain) with increasing gains.
    queue: Vec<(u64, f32)>,
    queue_head: usize,
    queue_len: usize,
    time: u64,

    envelope: f32,
    window: Vec<f32>,
    window_pos: usize,
    window_sum: f64,

    delay: Vec<[f32; 2]>,
    delay_pos: usize,
    lowest_gain: f32,
}

impl Limiter {
    pub fn new(rate: f32, s: &LimiterSettings) -> Self {
        let window = (rate * LOOK_AHEAD_SECS).round().max(1.0) as usize;
        let delay = window - 1 + FIR_DELAY;
        let mut limiter = Self {
            rate,
            wet: Ramp::new(if s.enabled { 1.0 } else { 0.0 }),
            dry: vec![[0.0; 2]; delay],
            drive: Ramp::new(db_to_gain(s.drive_db)),
            ceiling: 1.0,
            release: 0.0,
            fir: interpolator(),
            history: [[0.0; TAPS * 2]; 2],
            history_pos: 0,
            last_peak: 0.0,
            queue: vec![(0, 1.0); window],
            queue_head: 0,
            queue_len: 0,
            time: 0,
            envelope: 1.0,
            window: vec![1.0; window],
            window_pos: 0,
            window_sum: window as f64,
            delay: vec![[0.0; 2]; delay],
            delay_pos: 0,
            lowest_gain: 1.0,
        };
        limiter.set(s);
        limiter
    }

    pub fn set(&mut self, s: &LimiterSettings) {
        self.wet.set(if s.enabled { 1.0 } else { 0.0 });
        self.drive.set(db_to_gain(s.drive_db));
        self.ceiling = db_to_gain(s.ceiling_dbtp - MARGIN_DB);
        self.release = 1.0 - (-1.0 / (s.release_ms * 0.001 * self.rate)).exp();
    }

    /// How many frames later the audio comes out. Does not depend on the settings.
    pub fn delay_frames(&self) -> usize {
        self.delay.len()
    }

    /// Strongest reduction since the last call.
    pub fn take_reduction_db(&mut self) -> f32 {
        gain_to_db(std::mem::replace(&mut self.lowest_gain, 1.0))
    }

    /// Highest absolute value around the sample that is `FIR_DELAY` frames old.
    #[inline]
    fn true_peak(&mut self, frame: [f32; 2]) -> f32 {
        let pos = self.history_pos;
        let mut peak = 0.0f32;
        for (history, x) in self.history.iter_mut().zip(frame) {
            // Written twice so that the last TAPS samples are always contiguous.
            history[pos] = x;
            history[pos + TAPS] = x;
            let recent = &history[pos + 1..pos + 1 + TAPS];
            peak = peak.max(recent[TAPS - 1 - FIR_DELAY].abs());
            for phase in &self.fir {
                let y: f32 = recent.iter().zip(phase).map(|(a, b)| a * b).sum();
                peak = peak.max(y.abs());
            }
        }
        self.history_pos = (pos + 1) % TAPS;
        peak
    }

    /// Minimum of the gains in the look-ahead window.
    #[inline]
    fn sliding_min(&mut self, gain: f32) -> f32 {
        let window = self.queue.len();
        while self.queue_len > 0 {
            let tail = (self.queue_head + self.queue_len - 1) % window;
            if self.queue[tail].1 < gain {
                break;
            }
            self.queue_len -= 1;
        }
        if self.queue_len > 0 && self.queue[self.queue_head].0 + window as u64 <= self.time {
            self.queue_head = (self.queue_head + 1) % window;
            self.queue_len -= 1;
        }
        self.queue[(self.queue_head + self.queue_len) % window] = (self.time, gain);
        self.queue_len += 1;
        self.time += 1;
        self.queue[self.queue_head].1
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        for frame in audio.chunks_exact_mut(2) {
            let drive = self.drive.next();
            let mut x = [frame[0] * drive, frame[1] * drive];
            for v in &mut x {
                // One bad sample would otherwise poison the state for good.
                *v = if v.is_finite() {
                    v.clamp(-64.0, 64.0)
                } else {
                    0.0
                };
            }

            // An interpolated peak lies between two samples, and both need the gain.
            let peak_now = self.true_peak(x);
            let peak = peak_now.max(self.last_peak);
            self.last_peak = peak_now;
            let needed = if peak > self.ceiling {
                self.ceiling / peak
            } else {
                1.0
            };

            let held = self.sliding_min(needed);
            self.envelope = held.min(self.envelope + self.release * (1.0 - self.envelope));

            self.window_sum += self.envelope as f64 - self.window[self.window_pos] as f64;
            self.window[self.window_pos] = self.envelope;
            self.window_pos += 1;
            if self.window_pos == self.window.len() {
                self.window_pos = 0;
                self.window_sum = self.window.iter().map(|&g| g as f64).sum();
            }
            let gain = ((self.window_sum / self.window.len() as f64) as f32).min(1.0);
            let wet = self.wet.next();
            self.lowest_gain = self.lowest_gain.min(1.0 - wet * (1.0 - gain));
            let dry = std::mem::replace(&mut self.dry[self.delay_pos], [frame[0], frame[1]]);

            let delayed = std::mem::replace(&mut self.delay[self.delay_pos], x);
            self.delay_pos = (self.delay_pos + 1) % self.delay.len();
            for ch in 0..2 {
                let limited = (delayed[ch] * gain).clamp(-self.ceiling, self.ceiling);
                frame[ch] = if wet == 1.0 {
                    limited
                } else {
                    dry[ch] + wet * (limited - dry[ch])
                };
            }
        }
    }
}

/// Windowed-sinc filters that estimate the signal 1/4, 2/4 and 3/4 of the way between samples.
fn interpolator() -> [[f32; TAPS]; PHASES - 1] {
    std::array::from_fn(|p| {
        let fraction = (p + 1) as f64 / PHASES as f64;
        let mut taps: [f64; TAPS] = std::array::from_fn(|i| {
            // Distance from tap i to the interpolated point, in samples.
            let t = i as f64 - (TAPS - 1 - FIR_DELAY) as f64 - fraction;
            let sinc = (PI * t).sin() / (PI * t);
            let w = (PI * t / TAPS as f64).cos().powi(2);
            sinc * w
        });
        let sum: f64 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        taps.map(|t| t as f32)
    })
}
