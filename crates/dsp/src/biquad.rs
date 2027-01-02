//! Second-order filters whose coefficients can be changed while audio is running.

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use crate::RAMP_SAMPLES;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Coeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// Butterworth quality factor.
pub(crate) const Q_BUTTERWORTH: f64 = FRAC_1_SQRT_2;

impl Coeffs {
    /// True when the filter passes everything unchanged: its zeros sit on top of its poles.
    ///
    /// A switched-off EQ band is such a filter, rather than one with no poles at all. Ramping to the
    /// latter would change the bass gain within a single sample.
    pub fn is_unity(&self) -> bool {
        self.b0 == 1.0 && self.b1 == self.a1 && self.b2 == self.a2
    }

    fn normalized(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn angle(rate: f32, freq: f64, q: f64) -> (f64, f64) {
        // Settings are valid for every sample rate; filters only below half of it.
        let w = 2.0 * PI * (freq / rate as f64).min(0.49);
        (w.cos(), w.sin() / (2.0 * q))
    }

    pub fn low_pass(rate: f32, freq: f64, q: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        let b = (1.0 - cos) / 2.0;
        Self::normalized(b, 2.0 * b, b, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
    }

    pub fn high_pass(rate: f32, freq: f64, q: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        let b = (1.0 + cos) / 2.0;
        Self::normalized(b, -2.0 * b, b, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
    }

    pub fn all_pass(rate: f32, freq: f64, q: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        Self::normalized(
            1.0 - alpha,
            -2.0 * cos,
            1.0 + alpha,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        )
    }

    /// Passes `freq` unchanged and gets quieter away from it.
    pub fn band_pass(rate: f32, freq: f64, q: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        Self::normalized(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
    }

    pub fn notch(rate: f32, freq: f64, q: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        Self::normalized(1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
    }

    pub fn bell(rate: f32, freq: f64, q: f64, gain_db: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        let a = 10f64.powf(gain_db / 40.0);
        Self::normalized(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        )
    }

    pub fn low_shelf(rate: f32, freq: f64, q: f64, gain_db: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        let a = 10f64.powf(gain_db / 40.0);
        let k = 2.0 * a.sqrt() * alpha;
        Self::normalized(
            a * ((a + 1.0) - (a - 1.0) * cos + k),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - k),
            (a + 1.0) + (a - 1.0) * cos + k,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - k,
        )
    }

    pub fn high_shelf(rate: f32, freq: f64, q: f64, gain_db: f64) -> Self {
        let (cos, alpha) = Self::angle(rate, freq, q);
        let a = 10f64.powf(gain_db / 40.0);
        let k = 2.0 * a.sqrt() * alpha;
        Self::normalized(
            a * ((a + 1.0) + (a - 1.0) * cos + k),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - k),
            (a + 1.0) - (a - 1.0) * cos + k,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - k,
        )
    }

    /// Gain at `freq` in dB.
    pub fn gain_db(&self, rate: f32, freq: f64) -> f64 {
        let w = 2.0 * PI * freq / rate as f64;
        let power = |x: f64, y: f64, z: f64| {
            let re = x + y * w.cos() + z * (2.0 * w).cos();
            let im = y * w.sin() + z * (2.0 * w).sin();
            re * re + im * im
        };
        let (b, a) = (
            power(self.b0, self.b1, self.b2),
            power(1.0, self.a1, self.a2),
        );
        10.0 * (b / a).max(1e-20).log10()
    }

    fn map2(self, other: Self, f: impl Fn(f64, f64) -> f64) -> Self {
        Self {
            b0: f(self.b0, other.b0),
            b1: f(self.b1, other.b1),
            b2: f(self.b2, other.b2),
            a1: f(self.a1, other.a1),
            a2: f(self.a2, other.a2),
        }
    }
}

/// A stereo biquad (transposed direct form II).
///
/// Coefficients move in a straight line towards their target. The set of stable `(a1, a2)` pairs is
/// convex, so every intermediate filter is stable as well.
#[derive(Clone, Debug)]
pub(crate) struct Biquad {
    current: Coeffs,
    target: Coeffs,
    step: Coeffs,
    left: u32,
    z: [[f64; 2]; 2],
}

impl Biquad {
    pub fn new(coeffs: Coeffs) -> Self {
        Self {
            current: coeffs,
            target: coeffs,
            step: coeffs,
            left: 0,
            z: [[0.0; 2]; 2],
        }
    }

    pub fn set(&mut self, target: Coeffs) {
        if target != self.target {
            self.glide(target, RAMP_SAMPLES);
        }
    }

    /// Reaches the target after `samples`.
    pub fn glide(&mut self, target: Coeffs, samples: u32) {
        self.target = target;
        self.left = samples;
        self.step = target.map2(self.current, |t, c| (t - c) / samples as f64);
    }

    /// True when the filter does nothing and can be skipped. Once unity is reached the remaining
    /// state still has to fade out before that is the case.
    fn is_idle(&self) -> bool {
        self.left == 0 && self.current.is_unity() && self.z == [[0.0; 2]; 2]
    }

    pub fn is_gliding(&self) -> bool {
        self.left > 0
    }

    pub fn reset(&mut self) {
        self.z = [[0.0; 2]; 2];
    }

    #[inline]
    pub fn tick(&mut self, frame: [f32; 2]) -> [f32; 2] {
        if self.left > 0 {
            self.left -= 1;
            self.current = if self.left == 0 {
                self.target
            } else {
                self.current.map2(self.step, |c, s| c + s)
            };
        }
        let c = &self.current;
        let mut out = [0.0; 2];
        for ch in 0..2 {
            let x = frame[ch] as f64;
            let z = &mut self.z[ch];
            let y = c.b0 * x + z[0];
            z[0] = c.b1 * x - c.a1 * y + z[1];
            z[1] = c.b2 * x - c.a2 * y;
            out[ch] = y as f32;
        }
        out
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        if self.is_idle() {
            return;
        }
        for frame in audio.chunks_exact_mut(2) {
            let y = self.tick([frame[0], frame[1]]);
            frame.copy_from_slice(&y);
        }
        self.flush_denormals();
    }

    /// Denormal numbers are very slow on some CPUs and appear when the input goes silent.
    pub fn flush_denormals(&mut self) {
        // For a unity filter the state is only a leftover, and inaudible much sooner.
        let threshold = if self.left == 0 && self.current.is_unity() {
            1e-8
        } else {
            1e-30
        };
        for z in self.z.iter_mut().flatten() {
            if z.abs() < threshold {
                *z = 0.0;
            }
        }
    }
}
