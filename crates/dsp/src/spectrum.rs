//! Spectrum analyzer for the display. Only runs while somebody looks at it.

use std::f32::consts::TAU;
use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};

/// About 170 ms. Shorter windows cannot tell low notes apart.
const SIZE: usize = 8192;
/// Points of the display, evenly spaced on a logarithmic scale from 20 Hz to 20 kHz.
pub const SPECTRUM_BANDS: usize = 121;
const LOWEST: f32 = 20.0;
const HIGHEST: f32 = 20_000.0;
/// Every point covers a sixth of an octave.
const WIDTH_OCTAVES: f32 = 1.0 / 6.0;
/// The window spreads a pure tone over this many bins.
const MIN_BINS: f32 = 3.0;
const FLOOR_DB: f32 = -100.0;

/// Levels in dB. A sine wave at full scale reaches 0.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spectrum {
    /// After the high-pass filter, before automatic level control.
    pub agc_input: Vec<f32>,
    /// After automatic level control, before the equalizer.
    pub input: Vec<f32>,
    /// Before and after the multiband compressor.
    pub eq_output: Vec<f32>,
    pub multiband_output: Vec<f32>,
    /// After stereo processing and the global bypass mix, before the limiter.
    pub limiter_input: Vec<f32>,
    /// Mid and side spectra at the limiter input, with 0.5 channel normalization.
    pub mid: Vec<f32>,
    pub side: Vec<f32>,
    /// L/R normalized cross-correlation over the FFT window. Undefined in silence.
    pub correlation: Option<f32>,
    /// What listeners hear.
    pub output: Vec<f32>,
}

/// The last samples of a stereo signal. Left and right are the two parts of a complex number.
#[derive(Clone)]
pub(crate) struct Tap {
    ring: Vec<Complex32>,
    at: usize,
}

impl Tap {
    fn new() -> Self {
        Self {
            ring: vec![Complex32::ZERO; SIZE],
            at: 0,
        }
    }

    pub fn add(&mut self, audio: &[f32]) {
        for frame in audio.chunks_exact(2) {
            self.ring[self.at] = Complex32::new(frame[0], frame[1]);
            self.at = (self.at + 1) % SIZE;
        }
    }
}

#[derive(Clone)]
pub(crate) struct Analyzer {
    rate: f32,
    pub agc_input: Tap,
    pub input: Tap,
    pub eq_output: Tap,
    pub multiband_output: Tap,
    pub limiter_input: Tap,
    pub output: Tap,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Turns the power of a bin into the power of the tone that caused it.
    scale: f32,
    work: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Analyzer {
    pub fn new(rate: f32) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(SIZE);
        let window: Vec<f32> = (0..SIZE)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / SIZE as f32).cos())
            .collect();
        let energy: f32 = window.iter().map(|w| w * w).sum();
        Self {
            rate,
            agc_input: Tap::new(),
            input: Tap::new(),
            eq_output: Tap::new(),
            multiband_output: Tap::new(),
            limiter_input: Tap::new(),
            output: Tap::new(),
            scratch: vec![Complex32::ZERO; fft.get_inplace_scratch_len()],
            work: vec![Complex32::ZERO; SIZE],
            fft,
            window,
            // Both channels and both halves of the spectrum are added up.
            scale: 1.0 / (SIZE as f32 * energy),
        }
    }

    pub fn spectrum(&mut self) -> Spectrum {
        let Self {
            rate,
            agc_input,
            input,
            eq_output,
            multiband_output,
            limiter_input,
            output,
            fft,
            window,
            scale,
            work,
            scratch,
        } = self;
        // Reuse the plan, scratch memory and a single FFT per stereo signal.
        let mut levels = |tap: &Tap| {
            for (i, (x, w)) in work.iter_mut().zip(window.iter()).enumerate() {
                *x = tap.ring[(tap.at + i) % SIZE] * *w;
            }
            fft.process_with_scratch(work, scratch);
            let power = |k: usize| (work[k].norm_sqr() + work[SIZE - k].norm_sqr()) * *scale;
            (0..SPECTRUM_BANDS)
                .map(|i| level(*rate, i, power))
                .collect()
        };
        let agc_input = levels(agc_input);
        let input = levels(input);
        let eq_output = levels(eq_output);
        let multiband_output = levels(multiband_output);
        let output = levels(output);
        let combined = levels(limiter_input);
        // Unpack L and R from the last complex transform. Their sum/difference
        // already cancel the factor of two used to normalize mid and side.
        let component = |sign: f32| {
            let power = |k: usize| {
                let a = work[k];
                let b = work[SIZE - k].conj();
                let twice_l = a + b;
                let twice_r = (a - b) * Complex32::new(0., -1.);
                (twice_l + twice_r * sign).norm_sqr() * (0.25 * *scale)
            };
            (0..SPECTRUM_BANDS)
                .map(|i| level(*rate, i, power))
                .collect()
        };
        let (mut ll, mut rr, mut lr) = (0., 0., 0.);
        for frame in &limiter_input.ring {
            ll += frame.re * frame.re;
            rr += frame.im * frame.im;
            lr += frame.re * frame.im;
        }
        let norm = (ll * rr).sqrt();
        let correlation = (norm > 1e-8).then(|| (lr / norm).clamp(-1., 1.));
        Spectrum {
            agc_input,
            input,
            eq_output,
            multiband_output,
            limiter_input: combined,
            output,
            mid: component(1.),
            side: component(-1.),
            correlation,
        }
    }
}

fn level(rate: f32, point: usize, power: impl Fn(usize) -> f32) -> f32 {
    let at = point as f32 / (SPECTRUM_BANDS - 1) as f32;
    let center = LOWEST * (HIGHEST / LOWEST).powf(at) / rate * SIZE as f32;
    let half = (center * (2f32.powf(WIDTH_OCTAVES / 2.0) - 2f32.powf(-WIDTH_OCTAVES / 2.0)) / 2.0)
        .max(MIN_BINS / 2.0);
    // Bin `k` reaches from k - ½ to k + ½.
    let (from, to) = ((center - half + 0.5).max(1.0), center + half + 0.5);
    let sum: f32 = (from as usize..=(to as usize).min(SIZE / 2 - 1))
        .map(|k| power(k) * (to.min(k as f32 + 1.0) - from.max(k as f32)).max(0.0))
        .sum();
    let db = (10.0 * sum.max(1e-12).log10()).max(FLOOR_DB);
    (db * 10.0).round() / 10.0
}
