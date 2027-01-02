use crate::biquad::{Biquad, Coeffs, Q_BUTTERWORTH};
use crate::settings::{EqBand, EqKind, EqSettings, HighPassSettings, MAX_EQ_BANDS};
use crate::{gain_to_db, Ramp, RAMP_SAMPLES};

/// 24 dB/octave Butterworth high-pass.
#[derive(Clone, Debug)]
pub(crate) struct HighPass {
    rate: f32,
    filters: [Biquad; 2],
    wet: Ramp,
}

impl HighPass {
    fn coeffs(rate: f32, s: &HighPassSettings) -> [Coeffs; 2] {
        // Pole quality factors of a 4th order Butterworth filter.
        [0.541_196_1, 1.306_563].map(|q| Coeffs::high_pass(rate, s.freq as f64, q))
    }

    pub fn new(rate: f32, s: &HighPassSettings) -> Self {
        Self {
            rate,
            filters: Self::coeffs(rate, s).map(Biquad::new),
            wet: Ramp::new(if s.enabled { 1.0 } else { 0.0 }),
        }
    }

    pub fn set(&mut self, s: &HighPassSettings) {
        for (filter, coeffs) in self.filters.iter_mut().zip(Self::coeffs(self.rate, s)) {
            filter.set(coeffs);
        }
        self.wet.set(if s.enabled { 1.0 } else { 0.0 });
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        if self.wet.is_settled_at(0.0) {
            self.filters.iter_mut().for_each(Biquad::reset);
            return;
        }
        for frame in audio.chunks_exact_mut(2) {
            let dry = [frame[0], frame[1]];
            let [a, b] = &mut self.filters;
            let filtered = b.tick(a.tick(dry));
            let wet = self.wet.next();
            for ch in 0..2 {
                frame[ch] = dry[ch] + wet * (filtered[ch] - dry[ch]);
            }
        }
        self.filters.iter_mut().for_each(Biquad::flush_denormals);
    }
}

/// How often a moving band gets new coefficients.
const CONTROL_FRAMES: usize = 16;
/// How long the detector remembers a peak. Bridges the gaps between the crests of low notes.
const DETECTOR_MS: f32 = 30.0;
/// Per control interval. Knobs of a moving band settle in roughly 20 ms.
const PARAMETER_SMOOTHING: f64 = 0.06;
/// How much of the level above the threshold a moving band takes away, before its range ends.
const SLOPE: f32 = 0.75;

fn coeffs(rate: f32, kind: EqKind, freq: f64, q: f64, gain: f64) -> Coeffs {
    match kind {
        // A shelf with a high Q rings; Butterworth is the steepest one without a bump.
        EqKind::LowShelf => Coeffs::low_shelf(rate, freq, q.min(Q_BUTTERWORTH), gain),
        EqKind::HighShelf => Coeffs::high_shelf(rate, freq, q.min(Q_BUTTERWORTH), gain),
        _ => Coeffs::bell(rate, freq, q, gain),
    }
}

fn band_coeffs(rate: f32, on: bool, b: &EqBand) -> Coeffs {
    let (freq, q) = (b.freq as f64, b.q as f64);
    match b.kind {
        EqKind::Notch if on => Coeffs::notch(rate, freq, q),
        EqKind::LowPass if on => Coeffs::low_pass(rate, freq, q),
        EqKind::HighPass if on => Coeffs::high_pass(rate, freq, q),
        EqKind::AllPass if on => Coeffs::all_pass(rate, freq, q),
        kind => coeffs(rate, kind, freq, q, if on { b.gain_db as f64 } else { 0.0 }),
    }
}

/// Selects what the band itself changes.
fn detector_coeffs(rate: f32, b: &EqBand) -> Coeffs {
    let freq = b.freq as f64;
    match b.kind {
        EqKind::LowShelf => Coeffs::low_pass(rate, freq, Q_BUTTERWORTH),
        EqKind::HighShelf => Coeffs::high_pass(rate, freq, Q_BUTTERWORTH),
        _ => Coeffs::band_pass(rate, freq, b.q as f64),
    }
}

/// Highest gain the equalizer can reach at any frequency, in dB. Never negative.
pub(crate) fn highest_gain_db(rate: f32, s: &EqSettings) -> f32 {
    if !s.enabled {
        return 0.0;
    }
    let bands: Vec<Coeffs> = s
        .bands
        .iter()
        .filter(|b| b.enabled)
        .map(|b| {
            let mut b = *b;
            if is_moving(true, &b) {
                b.gain_db += b.dynamic.range_db.max(0.0);
            }
            band_coeffs(rate, true, &b)
        })
        .collect();
    const POINTS: usize = 400;
    (0..=POINTS)
        .map(|i| 20.0 * 1000f64.powf(i as f64 / POINTS as f64))
        .filter(|freq| *freq < rate as f64 / 2.0)
        .map(|freq| bands.iter().map(|c| c.gain_db(rate, freq)).sum::<f64>() as f32)
        .fold(0.0, f32::max)
}

fn is_moving(on: bool, b: &EqBand) -> bool {
    let has_gain = matches!(b.kind, EqKind::Bell | EqKind::LowShelf | EqKind::HighShelf);
    on && b.dynamic.enabled && has_gain
}

#[derive(Clone, Debug)]
struct Band {
    rate: f32,
    settings: EqBand,
    filter: Biquad,
    detector: Biquad,
    moving: bool,
    attack: f32,
    release: f32,
    peak: f32,
    /// What the dynamics add to the gain at the moment.
    change_db: f32,
    /// Follow the settings smoothly while the band moves.
    freq: f64,
    q: f64,
    gain_db: f64,
    control: usize,
}

impl Band {
    fn new(rate: f32, on: bool, b: &EqBand) -> Self {
        let mut band = Self {
            rate,
            settings: *b,
            filter: Biquad::new(band_coeffs(rate, on, b)),
            detector: Biquad::new(detector_coeffs(rate, b)),
            moving: is_moving(on, b),
            attack: 0.0,
            release: 0.0,
            peak: 0.0,
            change_db: 0.0,
            freq: b.freq as f64,
            q: b.q as f64,
            gain_db: b.gain_db as f64,
            control: 0,
        };
        band.times();
        band
    }

    fn times(&mut self) {
        let rate = self.rate;
        let k = |ms: f32| 1.0 - (-(CONTROL_FRAMES as f32) / (ms * 0.001 * rate)).exp();
        self.attack = k(self.settings.dynamic.attack_ms);
        self.release = k(self.settings.dynamic.release_ms);
    }

    fn set(&mut self, on: bool, b: &EqBand) {
        let was_moving = std::mem::replace(&mut self.moving, is_moving(on, b));
        // Between two shapes there is no way through the parameters, only through the coefficients.
        let reshaped = self.settings.kind != b.kind;
        self.settings = *b;
        self.times();
        self.detector.set(detector_coeffs(self.rate, b));
        if !self.moving {
            self.filter.set(band_coeffs(self.rate, on, b));
            self.change_db = 0.0;
            self.peak = 0.0;
        }
        if !self.moving || !was_moving || reshaped {
            (self.freq, self.q, self.gain_db) = (b.freq as f64, b.q as f64, b.gain_db as f64);
        }
        if self.moving && (!was_moving || reshaped) {
            let gain = self.gain_db + self.change_db as f64;
            self.filter.glide(
                coeffs(self.rate, b.kind, self.freq, self.q, gain),
                RAMP_SAMPLES,
            );
        }
    }

    fn update(&mut self) {
        let level = gain_to_db(self.peak);
        self.peak *= (-(CONTROL_FRAMES as f32) / (DETECTOR_MS * 0.001 * self.rate)).exp();
        // A longer way, such as to another shape, is finished first. Nothing may add up meanwhile,
        // because it would be heard as a jump at the end.
        if self.filter.is_gliding() {
            return;
        }
        let b = &self.settings;
        let range = b.dynamic.range_db;
        let over = (level - b.dynamic.threshold_db).max(0.0);
        // Rises softly from the threshold on and approaches the range.
        let wanted = if range == 0.0 {
            0.0
        } else {
            range * (1.0 - (-SLOPE * over / range.abs()).exp())
        };
        let k = if wanted.abs() > self.change_db.abs() {
            self.attack
        } else {
            self.release
        };
        self.change_db += k * (wanted - self.change_db);

        self.freq *= (b.freq as f64 / self.freq).powf(PARAMETER_SMOOTHING);
        self.q += PARAMETER_SMOOTHING * (b.q as f64 - self.q);
        self.gain_db += PARAMETER_SMOOTHING * (b.gain_db as f64 - self.gain_db);
        let gain = self.gain_db + self.change_db as f64;
        self.filter.glide(
            coeffs(self.rate, b.kind, self.freq, self.q, gain),
            CONTROL_FRAMES as u32,
        );
    }

    /// `input` is the signal before the equalizer, so that bands do not influence each other.
    fn process(&mut self, audio: &mut [f32], input: &[f32]) {
        if !self.moving {
            self.filter.process(audio);
            return;
        }
        for (frame, input) in audio.chunks_exact_mut(2).zip(input.chunks_exact(2)) {
            let heard = self.detector.tick([input[0], input[1]]);
            self.peak = self.peak.max(heard[0].abs()).max(heard[1].abs());
            if self.control == 0 {
                self.update();
            }
            self.control = (self.control + 1) % CONTROL_FRAMES;
            frame.copy_from_slice(&self.filter.tick([frame[0], frame[1]]));
        }
        self.filter.flush_denormals();
        self.detector.flush_denormals();
    }
}

/// Always holds the highest number of bands, so that adding one does not need memory. Unused
/// bands cost nothing.
#[derive(Clone, Debug)]
pub(crate) struct Eq {
    bands: Vec<Band>,
    used: usize,
}

fn band_at(s: &EqSettings, i: usize) -> (bool, EqBand) {
    match s.bands.get(i) {
        Some(band) => (s.enabled && band.enabled, *band),
        None => (false, EqBand::default()),
    }
}

impl Eq {
    pub fn new(rate: f32, s: &EqSettings) -> Self {
        let band = |i| {
            let (on, band) = band_at(s, i);
            Band::new(rate, on, &band)
        };
        Self {
            bands: (0..MAX_EQ_BANDS).map(band).collect(),
            used: s.bands.len(),
        }
    }

    pub fn set(&mut self, s: &EqSettings) {
        for (i, band) in self.bands.iter_mut().enumerate() {
            let (on, mut settings) = band_at(s, i);
            if i >= s.bands.len() {
                // A band that was removed fades out where it is.
                settings = EqBand {
                    enabled: false,
                    ..band.settings
                };
            }
            band.set(on, &settings);
        }
        self.used = s.bands.len();
    }

    /// What the dynamics of every band add to its gain at the moment.
    pub fn change_db(&self) -> Vec<f32> {
        self.bands[..self.used]
            .iter()
            .map(|b| b.change_db)
            .collect()
    }

    pub fn level_db(&self) -> Vec<f32> {
        self.bands[..self.used]
            .iter()
            .map(|b| gain_to_db(b.peak).max(-100.0))
            .collect()
    }

    /// `input` is a copy of `audio`.
    pub fn process(&mut self, audio: &mut [f32], input: &[f32]) {
        self.bands.iter_mut().for_each(|b| b.process(audio, input));
    }
}
