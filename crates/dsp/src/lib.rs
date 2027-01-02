//! Real-time audio processing of one speaker.
//!
//! The processors come from RustyCast (MIT, see `LICENSE-RUSTYCAST`), made independent of the
//! sample rate and extended with what a loudspeaker needs: crossovers, channel routing, trim,
//! delay and polarity.
//!
//! All processing works on interleaved stereo `f32`. Nothing here performs I/O, and nothing
//! allocates once a [`Chain`] has been built.
//!
//! A chain delays the audio by [`Chain::latency_frames`]. That figure depends on the sample rate
//! only, never on the settings, so the player can subtract it from the playout time.

// `as_chunks` needs Rust 1.88.
#![allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]

mod agc;
mod biquad;
mod chain;
mod eq;
mod limiter;
mod loudness;
mod multiband;
mod settings;
mod speaker;
mod spectrum;
mod stereo;

pub use chain::{preamp_db, Chain, Meters};
pub use loudness::{energy_to_lufs, KWeighting, LoudnessMeter};
pub use settings::*;
pub use spectrum::{Spectrum, SPECTRUM_BANDS};

pub const CHANNELS: usize = 2;

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-9).log10()
}

/// Linear parameter smoothing, so that changes never click.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ramp {
    current: f32,
    target: f32,
    step: f32,
    left: u32,
}

pub(crate) const RAMP_SAMPLES: u32 = 1024;

impl Ramp {
    pub fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    pub fn set(&mut self, target: f32) {
        if target != self.target {
            self.target = target;
            self.left = RAMP_SAMPLES;
            self.step = (target - self.current) / RAMP_SAMPLES as f32;
        }
    }

    #[inline]
    pub fn next(&mut self) -> f32 {
        if self.left > 0 {
            self.left -= 1;
            self.current = if self.left == 0 {
                self.target
            } else {
                self.current + self.step
            };
        }
        self.current
    }

    /// True when the value is, and will stay, exactly `value`.
    pub fn is_settled_at(&self, value: f32) -> bool {
        self.left == 0 && self.current == value
    }
}
