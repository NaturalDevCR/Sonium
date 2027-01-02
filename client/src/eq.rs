//! Per-client biquad peaking-EQ DSP.
//!
//! Implements second-order IIR peaking EQ filters using the Audio EQ Cookbook
//! coefficients by Robert Bristow-Johnson.  Processes interleaved i16 PCM in-place.

use sonium_protocol::messages::EqBand;

/// State for a single-channel biquad section (Direct Form I).
#[derive(Clone)]
struct BiquadState {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32, // already divided by a0
    x1: f32,
    x2: f32, // input delay
    y1: f32,
    y2: f32, // output delay
}

impl BiquadState {
    /// Compute biquad coefficients for the given band and sample rate.
    fn from_band(band: &EqBand, sample_rate: u32) -> Self {
        use sonium_protocol::messages::FilterType;

        let sr = sample_rate as f32;
        // Filters are only stable between 0 Hz and half the sample rate. The
        // same EQ may be used with a stream of a lower rate.
        let f0 = (band.freq_hz as f32).clamp(10.0, sr * 0.49);
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let q = band.q.clamp(0.1, 10.0);
        let alpha = sin_w0 / (2.0 * q);

        let (b0, b1, b2, a0, a1, a2) = match band.filter_type {
            FilterType::Peaking => {
                let gain_db = band.gain_db.clamp(-24.0, 24.0);
                let a = 10.0_f32.powf(gain_db / 40.0); // sqrt(10^(gain/20))
                (
                    1.0 + alpha * a,
                    -2.0 * cos_w0,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos_w0,
                    1.0 - alpha / a,
                )
            }
            FilterType::HighPass => (
                (1.0 + cos_w0) / 2.0,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::LowPass => (
                (1.0 - cos_w0) / 2.0,
                1.0 - cos_w0,
                (1.0 - cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::LowShelf => {
                let gain_db = band.gain_db.clamp(-24.0, 24.0);
                let a = 10.0_f32.powf(gain_db / 40.0);
                let sqrt_a_2_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + sqrt_a_2_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - sqrt_a_2_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + sqrt_a_2_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - sqrt_a_2_alpha,
                )
            }
            FilterType::HighShelf => {
                let gain_db = band.gain_db.clamp(-24.0, 24.0);
                let a = 10.0_f32.powf(gain_db / 40.0);
                let sqrt_a_2_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + sqrt_a_2_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - sqrt_a_2_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + sqrt_a_2_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - sqrt_a_2_alpha,
                )
            }
            FilterType::Notch => (
                1.0,
                -2.0 * cos_w0,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
        };

        // Normalise by a0
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    /// Process one sample and return the filtered output.
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// A single EQ band: one biquad state per channel.
struct BandFilter {
    channels: Vec<BiquadState>,
    sections: usize,
}

impl BandFilter {
    fn new(band: &EqBand, sample_rate: u32, n_channels: usize) -> Self {
        let proto = BiquadState::from_band(band, sample_rate);
        let sections = match band.filter_type {
            sonium_protocol::messages::FilterType::HighPass
            | sonium_protocol::messages::FilterType::LowPass => {
                (band.slope_db_per_oct.clamp(12, 48) / 12) as usize
            }
            _ => 1,
        };
        Self {
            channels: vec![proto; n_channels * sections],
            sections,
        }
    }

    /// Process one sample on the given channel.
    #[inline]
    fn process(&mut self, ch: usize, x: f32) -> f32 {
        let mut y = x;
        let n_channels = self.channels.len() / self.sections;
        for section in 0..self.sections {
            y = self.channels[section * n_channels + ch].process(y);
        }
        y
    }
}

/// Compiled EQ — one `BandFilter` per band.
///
/// Rebuilt whenever the eq_bands or sample-format changes.
pub struct EqProcessor {
    bands: Vec<BandFilter>,
    n_channels: usize,
}

impl EqProcessor {
    /// Build an EQ processor for the given bands, sample rate, and channel count.
    pub fn new(bands: &[EqBand], sample_rate: u32, n_channels: usize) -> Self {
        Self {
            bands: bands
                .iter()
                .filter(|b| b.enabled)
                .map(|b| BandFilter::new(b, sample_rate, n_channels))
                .collect(),
            n_channels,
        }
    }

    /// Apply all EQ bands to interleaved i16 PCM in-place.
    ///
    /// `samples` must be interleaved: `[L0, R0, L1, R1, …]`
    pub fn apply(&mut self, samples: &mut [i16]) {
        if self.bands.is_empty() {
            return;
        }

        for (i, s) in samples.iter_mut().enumerate() {
            let ch = i % self.n_channels;
            let mut x = *s as f32;
            for band in &mut self.bands {
                x = band.process(ch, x);
            }
            *s = x.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
    }
}

/// EQ wrapper that crossfades between configurations to avoid clicks/dropouts
/// when the operator edits filters in real time.
pub struct SmoothedEqProcessor {
    current: Option<EqProcessor>,
    pending: Option<Option<EqProcessor>>,
    remaining_samples: usize,
    total_samples: usize,
    sample_rate: u32,
    n_channels: usize,
}

impl SmoothedEqProcessor {
    pub fn new(enabled: bool, bands: &[EqBand], sample_rate: u32, n_channels: usize) -> Self {
        Self {
            current: build_eq(enabled, bands, sample_rate, n_channels),
            pending: None,
            remaining_samples: 0,
            total_samples: 0,
            sample_rate,
            n_channels,
        }
    }

    pub fn set_config(&mut self, enabled: bool, bands: &[EqBand]) {
        let next = build_eq(enabled, bands, self.sample_rate, self.n_channels);
        let fade_frames = (self.sample_rate / 80).max(128);
        self.pending = Some(next);
        self.total_samples = fade_frames as usize * self.n_channels;
        self.remaining_samples = self.total_samples;
    }

    pub fn apply(&mut self, samples: &mut [i16]) {
        if self.pending.is_none() {
            if let Some(eq) = self.current.as_mut() {
                eq.apply(samples);
            }
            return;
        }

        let mut next_samples = samples.to_vec();
        if let Some(eq) = self.current.as_mut() {
            eq.apply(samples);
        }
        if let Some(next) = self.pending.as_mut().and_then(|p| p.as_mut()) {
            next.apply(&mut next_samples);
        }

        for (old, next) in samples.iter_mut().zip(next_samples.iter()) {
            if self.remaining_samples == 0 {
                *old = *next;
                continue;
            }
            let progressed = self.total_samples - self.remaining_samples;
            let mix = progressed as f32 / self.total_samples.max(1) as f32;
            let y = (*old as f32 * (1.0 - mix)) + (*next as f32 * mix);
            *old = y.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            self.remaining_samples -= 1;
        }

        if self.remaining_samples == 0 {
            self.current = self.pending.take().unwrap_or(None);
        }
    }
}

/// Build an [`EqProcessor`] from a slice of `EqBand`, or `None` if the slice is empty or EQ is disabled.
pub fn build_eq(
    enabled: bool,
    bands: &[EqBand],
    sample_rate: u32,
    n_channels: usize,
) -> Option<EqProcessor> {
    if !enabled || bands.is_empty() {
        return None;
    }
    Some(EqProcessor::new(bands, sample_rate, n_channels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonium_protocol::messages::FilterType;

    #[test]
    fn bands_beyond_the_sample_rate_stay_stable() {
        use FilterType::*;
        for filter_type in [Peaking, HighPass, LowPass, LowShelf, HighShelf, Notch] {
            for freq_hz in [0, 4_000, 15_000, u32::MAX] {
                let band = EqBand {
                    filter_type,
                    freq_hz,
                    gain_db: 0.0,
                    q: 0.7,
                    slope_db_per_oct: 48,
                    enabled: true,
                };
                let mut eq = EqProcessor::new(&[band], 8_000, 1);
                let mut pcm = vec![0i16; 8_000];
                pcm[0] = 10_000;
                eq.apply(&mut pcm);
                let tail = pcm[4_000..].iter().map(|s| s.unsigned_abs()).max();
                assert!(tail < Some(100), "{filter_type:?} at {freq_hz} Hz rings");
            }
        }
    }
}
