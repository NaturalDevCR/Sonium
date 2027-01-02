//! Lightweight K-weighted loudness measurement (ITU-R BS.1770) for live control and metering.

use crate::biquad::{Biquad, Coeffs};

const BLOCKS: usize = 30;

pub(crate) const SILENCE_LUFS: f32 = -100.0;

/// The K-weighting filter of ITU-R BS.1770, derived for any sample rate.
#[derive(Clone, Debug)]
pub struct KWeighting {
    shelf: Biquad,
    high_pass: Biquad,
}

impl KWeighting {
    pub fn new(rate: f32) -> Self {
        let warp = |freq: f64| (std::f64::consts::PI * freq / rate as f64).tan();
        let (k, q) = (warp(1_681.974_450_955_533), 0.707_175_236_955_419_6);
        let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
        let band = high.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        let shelf = Coeffs {
            b0: (high + band * k / q + k * k) / a0,
            b1: 2.0 * (k * k - high) / a0,
            b2: (high - band * k / q + k * k) / a0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / q + k * k) / a0,
        };
        let (k, q) = (warp(38.135_470_876_024_44), 0.500_327_037_323_877_3);
        let a0 = 1.0 + k / q + k * k;
        let high_pass = Coeffs {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / q + k * k) / a0,
        };
        Self {
            shelf: Biquad::new(shelf),
            high_pass: Biquad::new(high_pass),
        }
    }

    /// Returns the summed energy of both channels for one frame.
    #[inline]
    pub fn energy(&mut self, frame: [f32; 2]) -> f64 {
        let shelved = self.shelf.tick(frame);
        let [l, r] = self.high_pass.tick(shelved);
        (l as f64).powi(2) + (r as f64).powi(2)
    }

    pub fn flush_denormals(&mut self) {
        self.shelf.flush_denormals();
        self.high_pass.flush_denormals();
    }
}

/// Loudness of the mean energy reported by [`KWeighting::energy`].
pub fn energy_to_lufs(energy: f64) -> f32 {
    if energy <= 1e-10 {
        SILENCE_LUFS
    } else {
        (-0.691 + 10.0 * energy.log10()) as f32
    }
}

/// Momentary (400 ms) and short-term (3 s) loudness of a stereo stream.
#[derive(Clone, Debug)]
pub struct LoudnessMeter {
    block_frames: u32,
    weighting: KWeighting,
    blocks: [f64; BLOCKS],
    next: usize,
    filled: usize,
    sum: f64,
    frames: u32,
}

impl LoudnessMeter {
    pub fn new(rate: f32) -> Self {
        Self {
            block_frames: (rate / 10.0) as u32,
            weighting: KWeighting::new(rate),
            blocks: [0.0; BLOCKS],
            next: 0,
            filled: 0,
            sum: 0.0,
            frames: 0,
        }
    }

    pub fn add(&mut self, audio: &[f32]) {
        for frame in audio.chunks_exact(2) {
            self.sum += self.weighting.energy([frame[0], frame[1]]);
            self.frames += 1;
            if self.frames == self.block_frames {
                self.blocks[self.next] = self.sum / self.block_frames as f64;
                self.next = (self.next + 1) % BLOCKS;
                self.filled = (self.filled + 1).min(BLOCKS);
                self.sum = 0.0;
                self.frames = 0;
            }
        }
        self.weighting.flush_denormals();
    }

    fn mean_of_last(&self, count: usize) -> f64 {
        let count = count.min(self.filled);
        if count == 0 {
            return 0.0;
        }
        let total: f64 = (1..=count)
            .map(|i| self.blocks[(self.next + BLOCKS - i) % BLOCKS])
            .sum();
        total / count as f64
    }

    pub fn momentary(&self) -> f32 {
        energy_to_lufs(self.mean_of_last(4))
    }

    pub fn short_term(&self) -> f32 {
        energy_to_lufs(self.mean_of_last(BLOCKS))
    }
}
