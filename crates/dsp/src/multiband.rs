//! Four-band compressor with Linkwitz-Riley crossovers.
//!
//! The signal is split at the middle crossover first, then each half is split again. Each half also
//! passes through an all-pass matching the crossover of the other half, so that the bands add up to
//! a flat response when no compression happens.

use crate::biquad::{Biquad, Coeffs, Q_BUTTERWORTH};
use crate::settings::{CompBand, MultibandSettings, COMP_BANDS};
use crate::{db_to_gain, gain_to_db, Ramp};

const CONTROL_FRAMES: usize = 8;
const KNEE_DB: f32 = 6.0;
/// How long the detector remembers a peak. Bridges the gaps between the crests of low notes.
const DETECTOR_MS: f32 = 30.0;
/// Per control interval; settles in roughly 50 ms.
const MAKEUP_SMOOTHING: f32 = 0.01;

#[derive(Clone, Debug)]
struct Split {
    low: [Biquad; 2],
    high: [Biquad; 2],
}

impl Split {
    fn new(rate: f32, freq: f32) -> Self {
        let (lp, hp) = Self::coeffs(rate, freq);
        Self {
            low: [Biquad::new(lp), Biquad::new(lp)],
            high: [Biquad::new(hp), Biquad::new(hp)],
        }
    }

    fn coeffs(rate: f32, freq: f32) -> (Coeffs, Coeffs) {
        (
            Coeffs::low_pass(rate, freq as f64, Q_BUTTERWORTH),
            Coeffs::high_pass(rate, freq as f64, Q_BUTTERWORTH),
        )
    }

    fn set(&mut self, rate: f32, freq: f32) {
        let (lp, hp) = Self::coeffs(rate, freq);
        self.low.iter_mut().for_each(|f| f.set(lp));
        self.high.iter_mut().for_each(|f| f.set(hp));
    }

    #[inline]
    fn tick(&mut self, x: [f32; 2]) -> ([f32; 2], [f32; 2]) {
        let [l0, l1] = &mut self.low;
        let [h0, h1] = &mut self.high;
        (l1.tick(l0.tick(x)), h1.tick(h0.tick(x)))
    }

    fn flush_denormals(&mut self) {
        self.low
            .iter_mut()
            .chain(&mut self.high)
            .for_each(Biquad::flush_denormals);
    }
}

#[derive(Clone, Debug)]
struct Compressor {
    rate: f32,
    settings: CompBand,
    attack: f32,
    release: f32,
    /// Follows the makeup setting smoothly.
    makeup_db: f32,
    /// Current reduction, zero or negative.
    reduction_db: f32,
    gain: f32,
    step: f32,
    peak: f32,
}

impl Compressor {
    fn new(rate: f32, s: CompBand) -> Self {
        let mut c = Self {
            rate,
            settings: s,
            attack: 0.0,
            release: 0.0,
            makeup_db: s.makeup_db,
            reduction_db: 0.0,
            gain: db_to_gain(s.makeup_db),
            step: 0.0,
            peak: 0.0,
        };
        c.set(s);
        c
    }

    fn set(&mut self, s: CompBand) {
        let rate = self.rate;
        let k = |ms: f32| 1.0 - (-(CONTROL_FRAMES as f32) / (ms * 0.001 * rate)).exp();
        self.settings = s;
        self.attack = k(s.attack_ms);
        self.release = k(s.release_ms);
    }

    fn wanted_reduction(&self, level_db: f32) -> f32 {
        let slope = 1.0 / self.settings.ratio - 1.0;
        let over = level_db - self.settings.threshold_db;
        if over <= -KNEE_DB / 2.0 {
            0.0
        } else if over < KNEE_DB / 2.0 {
            slope * (over + KNEE_DB / 2.0).powi(2) / (2.0 * KNEE_DB)
        } else {
            slope * over
        }
    }

    fn update(&mut self) {
        let wanted = self.wanted_reduction(gain_to_db(self.peak));
        let k = if wanted < self.reduction_db {
            self.attack
        } else {
            self.release
        };
        self.reduction_db += k * (wanted - self.reduction_db);
        self.makeup_db += MAKEUP_SMOOTHING * (self.settings.makeup_db - self.makeup_db);
        let target = db_to_gain(self.reduction_db + self.makeup_db);
        self.step = (target - self.gain) / CONTROL_FRAMES as f32;
        self.peak *= (-(CONTROL_FRAMES as f32) / (DETECTOR_MS * 0.001 * self.rate)).exp();
    }

    #[inline]
    fn tick(&mut self, x: [f32; 2]) -> [f32; 2] {
        self.peak = self.peak.max(x[0].abs()).max(x[1].abs());
        self.gain += self.step;
        [x[0] * self.gain, x[1] * self.gain]
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Multiband {
    rate: f32,
    middle: Split,
    lower: Split,
    upper: Split,
    /// Phase alignment for the lower and the upper half.
    align: [Biquad; 2],
    bands: [Compressor; COMP_BANDS],
    wet: Ramp,
    control: usize,
}

impl Multiband {
    pub fn new(rate: f32, s: &MultibandSettings) -> Self {
        let [f1, f2, f3] = s.crossovers;
        Self {
            rate,
            middle: Split::new(rate, f2),
            lower: Split::new(rate, f1),
            upper: Split::new(rate, f3),
            align: [f3, f1].map(|f| Biquad::new(Coeffs::all_pass(rate, f as f64, Q_BUTTERWORTH))),
            bands: s.bands.map(|band| Compressor::new(rate, band)),
            wet: Ramp::new(if s.enabled { 1.0 } else { 0.0 }),
            control: 0,
        }
    }

    pub fn set(&mut self, s: &MultibandSettings) {
        let [f1, f2, f3] = s.crossovers;
        self.middle.set(self.rate, f2);
        self.lower.set(self.rate, f1);
        self.upper.set(self.rate, f3);
        for (filter, f) in self.align.iter_mut().zip([f3, f1]) {
            filter.set(Coeffs::all_pass(self.rate, f as f64, Q_BUTTERWORTH));
        }
        for (comp, band) in self.bands.iter_mut().zip(s.bands) {
            comp.set(band);
        }
        self.wet.set(if s.enabled { 1.0 } else { 0.0 });
    }

    pub fn reduction_db(&self) -> [f32; COMP_BANDS] {
        if self.wet.is_settled_at(0.0) {
            return [0.0; COMP_BANDS];
        }
        std::array::from_fn(|i| self.bands[i].reduction_db)
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        if self.wet.is_settled_at(0.0) {
            return;
        }
        for frame in audio.chunks_exact_mut(2) {
            let dry = [frame[0], frame[1]];
            let (low, high) = self.middle.tick(dry);
            let [align_low, align_high] = &mut self.align;
            let (b0, b1) = self.lower.tick(align_low.tick(low));
            let (b2, b3) = self.upper.tick(align_high.tick(high));

            if self.control == 0 {
                self.bands.iter_mut().for_each(Compressor::update);
            }
            self.control = (self.control + 1) % CONTROL_FRAMES;

            let mut sum = [0.0f32; 2];
            for (comp, x) in self.bands.iter_mut().zip([b0, b1, b2, b3]) {
                let y = comp.tick(x);
                sum[0] += y[0];
                sum[1] += y[1];
            }
            let wet = self.wet.next();
            for ch in 0..2 {
                frame[ch] = dry[ch] + wet * (sum[ch] - dry[ch]);
            }
        }
        for split in [&mut self.middle, &mut self.lower, &mut self.upper] {
            split.flush_denormals();
        }
        self.align.iter_mut().for_each(Biquad::flush_denormals);
    }
}
