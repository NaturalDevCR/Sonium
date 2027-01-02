use serde::{Deserialize, Serialize};

use crate::agc::Agc;
use crate::eq::{highest_gain_db, Eq, HighPass};
use crate::limiter::Limiter;
use crate::loudness::LoudnessMeter;
use crate::multiband::Multiband;
use crate::settings::{DspSettings, COMP_BANDS};
use crate::speaker::Speaker;
use crate::spectrum::{Analyzer, Spectrum};
use crate::stereo::Stereo;
use crate::{gain_to_db, Ramp};

/// Internal work size: small enough for the stack, and a multiple of every control interval so that
/// results do not depend on how the caller slices the audio.
const CHUNK: usize = 240 * 2;
/// 24 dB over full scale. Real audio stays far below; a corrupt sample must not blind the AGC.
const INPUT_LIMIT: f32 = 16.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Meters {
    pub input_peak_db: f32,
    pub output_peak_db: f32,
    pub momentary_lufs: f32,
    pub short_term_lufs: f32,
    pub agc_gain_db: f32,
    /// What the dynamics of the equalizer add to the gain of every band.
    pub eq_change_db: Vec<f32>,
    /// Level around the frequency of every dynamic band, which its threshold is compared with.
    pub eq_level_db: Vec<f32>,
    pub band_reduction_db: [f32; COMP_BANDS],
    pub limiter_reduction_db: f32,
}

/// The complete processing chain of one speaker.
#[derive(Clone)]
pub struct Chain {
    rate: f32,
    settings: DspSettings,
    high_pass: HighPass,
    agc: Agc,
    eq: Eq,
    multiband: Multiband,
    stereo: Stereo,
    speaker: Speaker,
    limiter: Limiter,
    wet: Ramp,
    loudness: LoudnessMeter,
    input_peak: f32,
    output_peak: f32,
    analyzer: Option<Box<Analyzer>>,
}

/// The level change that makes room for the equalizer.
pub fn preamp_db(sample_rate: f32, s: &DspSettings) -> f32 {
    if s.bypass {
        0.0
    } else if s.preamp.auto {
        -highest_gain_db(sample_rate, &s.eq)
    } else {
        s.preamp.gain_db
    }
}

fn peak(audio: &[f32]) -> f32 {
    audio.iter().fold(0.0, |max, x| max.max(x.abs()))
}

impl Chain {
    /// Settings must have passed [`DspSettings::validate`].
    pub fn new(sample_rate: u32, settings: DspSettings) -> Self {
        let rate = sample_rate as f32;
        Self {
            rate,
            high_pass: HighPass::new(rate, &settings.high_pass),
            agc: Agc::new(rate, &settings.agc),
            eq: Eq::new(rate, &settings.eq),
            multiband: Multiband::new(rate, &settings.multiband),
            stereo: Stereo::new(rate, &settings.stereo),
            speaker: Speaker::new(rate, &settings.speaker, preamp_db(rate, &settings)),
            limiter: Limiter::new(rate, &settings.limiter),
            wet: Ramp::new(if settings.bypass { 0.0 } else { 1.0 }),
            loudness: LoudnessMeter::new(rate),
            input_peak: 0.0,
            output_peak: 0.0,
            analyzer: None,
            settings,
        }
    }

    /// How many frames later the audio comes out. It does not depend on the settings.
    pub fn latency_frames(&self) -> usize {
        self.limiter.delay_frames()
    }

    pub fn settings(&self) -> &DspSettings {
        &self.settings
    }

    /// Moves to new settings without interrupting the audio.
    ///
    /// Settings must have passed [`DspSettings::validate`].
    pub fn apply(&mut self, settings: DspSettings) {
        self.high_pass.set(&settings.high_pass);
        self.agc.set(&settings.agc);
        self.eq.set(&settings.eq);
        self.multiband.set(&settings.multiband);
        self.stereo.set(&settings.stereo);
        self.speaker
            .set(&settings.speaker, preamp_db(self.rate, &settings));
        self.limiter.set(&settings.limiter);
        self.wet.set(if settings.bypass { 0.0 } else { 1.0 });
        self.settings = settings;
    }

    pub fn process(&mut self, interleaved: &mut [f32]) {
        debug_assert!(interleaved.len().is_multiple_of(2));
        for chunk in interleaved.chunks_mut(CHUNK) {
            self.process_chunk(chunk);
        }
    }

    fn process_chunk(&mut self, audio: &mut [f32]) {
        for x in audio.iter_mut() {
            *x = if x.is_finite() {
                x.clamp(-INPUT_LIMIT, INPUT_LIMIT)
            } else {
                0.0
            };
        }
        self.input_peak = self.input_peak.max(peak(audio));

        let mut dry = [0.0f32; CHUNK];
        let dry = &mut dry[..audio.len()];
        dry.copy_from_slice(audio);

        self.high_pass.process(audio);
        if let Some(analyzer) = &mut self.analyzer {
            analyzer.agc_input.add(audio);
        }
        self.agc.process(audio);
        let mut before = [0.0f32; CHUNK];
        let before = &mut before[..audio.len()];
        before.copy_from_slice(audio);
        self.eq.process(audio, before);
        if let Some(analyzer) = &mut self.analyzer {
            analyzer.eq_output.add(audio);
        }
        self.multiband.process(audio);
        if let Some(analyzer) = &mut self.analyzer {
            analyzer.multiband_output.add(audio);
        }
        self.stereo.process(audio);

        if !self.wet.is_settled_at(1.0) {
            for (frame, dry) in audio.chunks_exact_mut(2).zip(dry.chunks_exact(2)) {
                let wet = self.wet.next();
                for ch in 0..2 {
                    frame[ch] = dry[ch] + wet * (frame[ch] - dry[ch]);
                }
            }
        }

        self.speaker.process(audio);

        if let Some(analyzer) = &mut self.analyzer {
            analyzer.limiter_input.add(audio);
        }
        self.limiter.process(audio);
        self.output_peak = self.output_peak.max(peak(audio));
        self.loudness.add(audio);
        if let Some(analyzer) = &mut self.analyzer {
            analyzer.input.add(before);
            analyzer.output.add(audio);
        }
    }

    /// Starts or stops the preparations for [`Self::spectrum`]. Starting needs memory.
    pub fn analyze(&mut self, on: bool) {
        if on != self.analyzer.is_some() {
            self.analyzer = on.then(|| Box::new(Analyzer::new(self.rate)));
        }
    }

    /// Spectra from the same time window at each stage of the chain.
    pub fn spectrum(&mut self) -> Option<Spectrum> {
        self.analyzer.as_mut().map(|a| a.spectrum())
    }

    /// Current readings. Peaks and limiter reduction cover the time since the previous call.
    pub fn take_meters(&mut self) -> Meters {
        Meters {
            input_peak_db: gain_to_db(std::mem::take(&mut self.input_peak)),
            output_peak_db: gain_to_db(std::mem::take(&mut self.output_peak)),
            momentary_lufs: self.loudness.momentary(),
            short_term_lufs: self.loudness.short_term(),
            agc_gain_db: if self.settings.bypass {
                0.0
            } else {
                self.agc.gain_db()
            },
            eq_change_db: if self.settings.bypass {
                vec![0.0; self.settings.eq.bands.len()]
            } else {
                self.eq.change_db()
            },
            eq_level_db: self.eq.level_db(),
            band_reduction_db: self.multiband.reduction_db(),
            limiter_reduction_db: self.limiter.take_reduction_db(),
        }
    }
}
