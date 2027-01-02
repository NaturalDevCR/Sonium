//! What happens to decoded audio before it is queued for playout: the EQ of the stream, the
//! processing of this speaker and the volume, in this order.
//!
//! The speaker processing delays the audio by a known number of frames. Everything it returns is
//! therefore scheduled earlier by exactly that time, so a speaker with processing stays in sync
//! with one without. [`AudioPath::take_report`] tells the server, which adds the same time to the
//! buffer of the stream; otherwise this client would have less time for late packets.

use sonium_common::SampleFormat;
use sonium_dsp::Chain;
use sonium_protocol::messages::{DspConfig, DspMeters, DspReport, EqBand, ServerSettings};

use crate::eq::SmoothedEqProcessor;

/// Timestamps of consecutive chunks may differ this much from the length of the audio.
const GAP_TOLERANCE_US: i64 = 2_000;
/// While somebody watches, the levels are measured this often.
const METERS_PER_SECOND: u32 = 12;

/// Audio and the server time at which it has to be heard.
pub type Scheduled = (i64, Vec<i16>);

#[derive(Default)]
pub struct AudioPath {
    format: Option<SampleFormat>,
    eq_enabled: bool,
    eq_bands: Vec<EqBand>,
    eq: Option<SmoothedEqProcessor>,
    dsp: Option<DspConfig>,
    chain: Option<Chain>,
    /// The chain is new: it starts with silence that nobody has to hear.
    starting: bool,
    /// A chain that was switched off and still holds the last few milliseconds.
    ending: Option<Chain>,
    dsp_error: Option<String>,
    reported: Option<DspReport>,
    /// Somebody watches the levels.
    metering: bool,
    /// Frames since the last measurement.
    unmeasured: usize,
    measured: Option<DspMeters>,
    volume: u8,
    muted: bool,
    soft_volume: SoftVolume,
    /// Timestamp at which the next chunk starts if nothing is missing.
    next_ts_us: Option<i64>,
}

impl AudioPath {
    pub fn new() -> Self {
        Self {
            volume: 100,
            ..Default::default()
        }
    }

    /// A new stream starts. Nothing of the old one is left.
    pub fn set_format(&mut self, format: SampleFormat) {
        self.format = Some(format);
        self.eq = Some(SmoothedEqProcessor::new(
            self.eq_enabled,
            &self.eq_bands,
            format.rate,
            format.channels as usize,
        ));
        self.chain = None;
        self.ending = None;
        self.next_ts_us = None;
        self.apply_dsp();
    }

    /// The server sends all settings whenever one of them changes.
    pub fn configure(&mut self, settings: &ServerSettings) {
        self.volume = settings.volume.min(100);
        self.muted = settings.muted;
        self.metering = settings.dsp_meters;
        if self.eq_enabled != settings.eq_enabled || self.eq_bands != settings.eq_bands {
            self.eq_enabled = settings.eq_enabled;
            self.eq_bands.clone_from(&settings.eq_bands);
            if let Some(eq) = self.eq.as_mut() {
                eq.set_config(self.eq_enabled, &self.eq_bands);
            }
        }
        let revision = |dsp: &Option<DspConfig>| dsp.as_ref().map(|d| d.revision);
        if revision(&self.dsp) != revision(&settings.dsp) {
            self.dsp.clone_from(&settings.dsp);
            self.apply_dsp();
        }
        if let Some(chain) = self.chain.as_mut() {
            chain.analyze(self.metering);
        }
    }

    fn apply_dsp(&mut self) {
        self.dsp_error = None;
        let Some(format) = self.format else {
            return;
        };
        let wanted = self.dsp.as_ref().filter(|dsp| dsp.enabled);
        let settings = match wanted.map(|dsp| dsp.settings.clone().unwrap_or_default()) {
            Some(_) if !matches!(format.channels, 1 | 2) => Err(format!(
                "{} channels are not supported, only mono and stereo",
                format.channels
            )),
            Some(settings) => match settings.validate() {
                Ok(()) => Ok(Some(settings)),
                Err(error) => Err(error.to_string()),
            },
            None => Ok(None),
        };
        match (settings, self.chain.as_mut()) {
            (Ok(Some(settings)), Some(chain)) => chain.apply(settings),
            (Ok(Some(settings)), None) => {
                let mut chain = Chain::new(format.rate, settings);
                chain.analyze(self.metering);
                self.chain = Some(chain);
                self.starting = true;
            }
            (Ok(None), _) => self.ending = self.chain.take().or(self.ending.take()),
            (Err(error), _) => {
                self.ending = self.chain.take().or(self.ending.take());
                self.dsp_error = Some(error);
            }
        }
    }

    fn latency_us(&self, chain: &Chain) -> i64 {
        let rate = self.format.map_or(48_000, |f| f.rate).max(1);
        (chain.latency_frames() as f64 * 1e6 / f64::from(rate)).round() as i64
    }

    /// What the server has to know, if that changed since the last call.
    pub fn take_report(&mut self) -> Option<DspReport> {
        // Servers that send no configuration do not know the report either.
        let dsp = self.dsp.as_ref()?;
        let format = self.format?;
        let report = DspReport {
            revision: dsp.revision,
            active: self.chain.is_some(),
            latency_us: self
                .chain
                .as_ref()
                .map_or(0, |chain| self.latency_us(chain) as u32),
            sample_rate: format.rate,
            error: self.dsp_error.clone(),
        };
        if self.reported.as_ref() == Some(&report) {
            return None;
        }
        self.reported = Some(report.clone());
        Some(report)
    }

    /// Levels of the speaker processing, if somebody watches and it is time for new ones.
    pub fn take_meters(&mut self) -> Option<DspMeters> {
        self.measured.take()
    }

    /// Process one decoded chunk. `ts_us` is its time on the server and `delay_us` how much later
    /// it has to be heard.
    pub fn process(
        &mut self,
        samples: &[i16],
        ts_us: i64,
        delay_us: i64,
        now_us: i64,
    ) -> Vec<Scheduled> {
        let Some(format) = self.format.filter(|f| f.rate > 0 && f.channels > 0) else {
            return Vec::new();
        };
        if samples.is_empty() {
            return Vec::new();
        }
        let channels = format.channels as usize;
        let rate = i64::from(format.rate);
        let frames = samples.len() / channels;
        let mut out = Vec::with_capacity(2);
        let tail = self.take_tail(ts_us, rate);
        if let Some((tail_ts_us, mut audio)) = tail {
            let length_us = (audio.len() / 2) as i64 * 1_000_000 / rate;
            // After a pause it is long over.
            if tail_ts_us + length_us + delay_us > now_us {
                audio = from_stereo(audio, channels);
                self.soft_volume
                    .apply(&mut audio, channels, self.volume, self.muted);
                out.push((tail_ts_us + delay_us, to_i16(&audio)));
            }
        }

        let mut audio: Vec<f32> = samples.iter().map(|s| f32::from(*s) / 32_768.0).collect();
        if let Some(eq) = self.eq.as_mut() {
            eq.apply(&mut audio);
        }
        let mut playout_us = ts_us + delay_us;
        if let Some(mut chain) = self.chain.take() {
            audio = to_stereo(audio, channels);
            chain.process(&mut audio);
            audio = from_stereo(audio, channels);
            if std::mem::take(&mut self.starting) {
                // What follows the audio from before, without a gap or an overlap.
                audio.drain(..(chain.latency_frames() * channels).min(audio.len()));
            } else {
                playout_us -= self.latency_us(&chain);
            }
            self.unmeasured += frames;
            if self.metering && self.unmeasured >= (format.rate / METERS_PER_SECOND) as usize {
                self.unmeasured = 0;
                self.measured = Some(DspMeters {
                    playout_us: ts_us + delay_us - self.latency_us(&chain)
                        + frames as i64 * 1_000_000 / rate,
                    meters: chain.take_meters(),
                    spectrum: chain.spectrum(),
                });
            }
            self.chain = Some(chain);
        }
        self.soft_volume
            .apply(&mut audio, channels, self.volume, self.muted);
        // Chunks can be shorter than the silence of a new chain.
        if !audio.is_empty() {
            out.push((playout_us, to_i16(&audio)));
        }

        self.next_ts_us = Some(ts_us + frames as i64 * 1_000_000 / rate);
        out
    }

    /// The end of the previous audio, if something else follows than its continuation. Without
    /// this it would stay in the chain and be heard with the next chunk, however late that is.
    fn take_tail(&mut self, ts_us: i64, rate: i64) -> Option<(i64, Vec<f32>)> {
        let ended = self.ending.take();
        let end_us = self.next_ts_us?;
        let gap_us = ts_us - end_us;
        let (latency_us, audio) = if let Some(mut chain) = ended {
            let mut audio = vec![0.0; chain.latency_frames() * 2];
            chain.process(&mut audio);
            (self.latency_us(&chain), audio)
        } else {
            let mut chain = self.chain.take()?;
            let latency_us = self.latency_us(&chain);
            let missing = if gap_us > GAP_TOLERANCE_US {
                (gap_us.min(1_000_000) * rate / 1_000_000) as usize
            } else {
                0
            };
            let mut audio = vec![0.0; missing.min(chain.latency_frames()) * 2];
            chain.process(&mut audio);
            self.chain = Some(chain);
            (latency_us, audio)
        };
        (!audio.is_empty()).then_some((end_us - latency_us, audio))
    }
}

fn to_stereo(audio: Vec<f32>, channels: usize) -> Vec<f32> {
    if channels == 2 {
        return audio;
    }
    audio.into_iter().flat_map(|x| [x, x]).collect()
}

/// A mono stream has one output, which gets the settings of the left one.
fn from_stereo(audio: Vec<f32>, channels: usize) -> Vec<f32> {
    if channels == 2 {
        return audio;
    }
    audio.into_iter().step_by(2).collect()
}

fn to_i16(audio: &[f32]) -> Vec<i16> {
    // The conversion saturates.
    audio
        .iter()
        .map(|x| (x * 32_768.0).round() as i16)
        .collect()
}

/// Client-side software volume.
///
/// Uses the same exponential curve as Snapcast's software mixer so that the
/// 0-100 slider (and Home Assistant's `volume_level`) feels perceptually even,
/// and ramps gain changes across a chunk so volume/mute changes never click.
#[derive(Default)]
struct SoftVolume {
    gain: Option<f32>,
}

impl SoftVolume {
    fn target_gain(volume: u8, muted: bool) -> f32 {
        if muted {
            return 0.0;
        }
        let v = f32::from(volume.min(100)) / 100.0;
        // (10^v - 1) / 9: 0 -> 0, 0.5 -> ~0.24 (-12 dB), 1 -> 1.
        (10f32.powf(v) - 1.0) / 9.0
    }

    fn apply(&mut self, samples: &mut [f32], channels: usize, volume: u8, muted: bool) {
        let target = Self::target_gain(volume, muted);
        let start = self.gain.unwrap_or(target);
        self.gain = Some(target);

        let channels = channels.max(1);
        let frames = samples.len() / channels;
        if frames == 0 {
            return;
        }

        if (start - target).abs() < 1e-6 {
            if target >= 1.0 {
                return;
            }
            if target <= 0.0 {
                samples.fill(0.0);
                return;
            }
            for sample in samples.iter_mut() {
                *sample *= target;
            }
            return;
        }

        // Linear gain ramp over the chunk (10-60 ms) — inaudible, click-free.
        let step = (target - start) / frames as f32;
        for (i, frame) in samples.chunks_mut(channels).enumerate() {
            let gain = start + step * (i + 1) as f32;
            for sample in frame {
                *sample *= gain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonium_protocol::messages::DspSettings;

    const DELAY_US: i64 = 1_000_000;
    const CHUNK: usize = 960;

    fn settings(revision: u64, enabled: bool, change: fn(&mut DspSettings)) -> ServerSettings {
        // Nothing that changes the samples, so that the outputs can be compared.
        let mut dsp = DspSettings::default();
        dsp.limiter.enabled = false;
        change(&mut dsp);
        ServerSettings {
            volume: 100,
            dsp: Some(DspConfig {
                revision,
                enabled,
                settings: enabled.then_some(dsp),
            }),
            ..Default::default()
        }
    }

    fn path(channels: u16, settings: &ServerSettings) -> AudioPath {
        let mut path = AudioPath::new();
        path.set_format(SampleFormat::new(48_000, 16, channels));
        path.configure(settings);
        path
    }

    fn noise(frames: usize, channels: usize, seed: u32) -> Vec<i16> {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        (0..frames * channels)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as i16) / 4
            })
            .collect()
    }

    /// Puts the audio where it is heard, in frames from `DELAY_US`.
    #[derive(Default)]
    struct Room(std::collections::BTreeMap<i64, i16>);

    impl Room {
        fn hear(&mut self, scheduled: Vec<Scheduled>, channels: usize) {
            for (playout_us, samples) in scheduled {
                let at = ((playout_us - DELAY_US) as f64 * 0.048).round() as i64;
                for (i, frame) in samples.chunks(channels).enumerate() {
                    let heard_twice = self.0.insert(at + i as i64, frame[0]);
                    assert_eq!(heard_twice, None, "overlap");
                }
            }
        }

        fn at(&self, frames: std::ops::Range<i64>) -> Vec<i16> {
            frames
                .map(|i| self.0.get(&i).copied().unwrap_or(0))
                .collect()
        }
    }

    fn ts(chunk: usize) -> i64 {
        chunk as i64 * 20_000
    }

    #[test]
    fn a_speaker_with_processing_is_heard_at_the_same_time_as_one_without() {
        for channels in [1, 2] {
            let mut plain = path(channels as u16, &settings(1, false, |_| ()));
            let mut processed = path(channels as u16, &settings(1, true, |_| ()));
            let (mut a, mut b) = (Room::default(), Room::default());
            for i in 0..50 {
                let chunk = noise(CHUNK, channels, i as u32 + 1);
                a.hear(plain.process(&chunk, ts(i), DELAY_US, 0), channels);
                b.hear(processed.process(&chunk, ts(i), DELAY_US, 0), channels);
            }
            let range = 0..49 * CHUNK as i64;
            assert!(a.at(range.clone()).iter().any(|x| *x != 0));
            assert_eq!(a.at(range.clone()), b.at(range), "{channels} channels");
        }
    }

    #[test]
    fn nothing_is_lost_when_it_is_switched_on_and_off() {
        let mut plain = path(2, &settings(1, false, |_| ()));
        let mut switched = path(2, &settings(1, false, |_| ()));
        let (mut a, mut b) = (Room::default(), Room::default());
        for i in 0..40 {
            if i % 10 == 5 {
                switched.configure(&settings(i as u64, i % 20 == 5, |_| ()));
            }
            let chunk = noise(CHUNK, 2, i as u32 + 1);
            a.hear(plain.process(&chunk, ts(i), DELAY_US, 0), 2);
            b.hear(switched.process(&chunk, ts(i), DELAY_US, 0), 2);
        }
        let range = 0..40 * CHUNK as i64;
        assert_eq!(a.at(range.clone()), b.at(range));
    }

    #[test]
    fn the_end_before_a_gap_is_heard_on_time() {
        for gap_ms in [3, 20, 400] {
            let mut plain = path(2, &settings(1, false, |_| ()));
            let mut processed = path(2, &settings(1, true, |_| ()));
            let (mut a, mut b) = (Room::default(), Room::default());
            let late = ts(1) + gap_ms * 1_000;
            for (i, at) in [(1, 0), (2, late), (3, late + ts(1))] {
                let chunk = noise(CHUNK, 2, i);
                a.hear(plain.process(&chunk, at, DELAY_US, 0), 2);
                b.hear(processed.process(&chunk, at, DELAY_US, 0), 2);
            }
            let range = 0..(late / 1_000 * 48 + CHUNK as i64);
            assert_eq!(a.at(range.clone()), b.at(range), "{gap_ms} ms");
        }
    }

    #[test]
    fn after_a_pause_nothing_old_is_played() {
        let mut processed = path(2, &settings(1, true, |_| ()));
        processed.process(&noise(CHUNK, 2, 1), 0, DELAY_US, 0);
        let resumed = 60_000_000;
        let out = processed.process(&[0; CHUNK * 2], resumed, DELAY_US, resumed);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.iter().all(|x| *x == 0), "left over from before");
    }

    #[test]
    fn reports_what_the_server_needs_and_only_changes() {
        let mut path = path(2, &settings(7, true, |_| ()));
        let report = path.take_report().unwrap();
        assert_eq!((report.revision, report.active), (7, true));
        assert_eq!((report.latency_us, report.sample_rate), (5_146, 48_000));
        assert_eq!(report.error, None);
        path.configure(&settings(7, true, |_| ()));
        assert_eq!(path.take_report(), None);

        path.set_format(SampleFormat::new(44_100, 16, 2));
        let report = path.take_report().unwrap();
        assert_eq!(report.sample_rate, 44_100);
        assert!((5_000..5_300).contains(&report.latency_us));

        path.configure(&settings(8, false, |_| ()));
        let report = path.take_report().unwrap();
        assert_eq!((report.active, report.latency_us), (false, 0));
    }

    #[test]
    fn says_why_it_cannot_process() {
        let mut surround = path(6, &settings(1, true, |_| ()));
        let report = surround.take_report().unwrap();
        assert!(!report.active && report.latency_us == 0);
        assert!(report.error.unwrap().contains("6 channels"));
        let chunk = noise(CHUNK, 6, 1);
        let out = surround.process(&chunk, 0, DELAY_US, 0);
        assert_eq!(out, [(DELAY_US, chunk)], "still plays");

        let mut wrong = path(2, &settings(1, true, |s| s.limiter.drive_db = 99.0));
        assert!(wrong.take_report().unwrap().error.is_some());
    }

    #[test]
    fn measures_only_while_somebody_watches() {
        let mut watched = settings(1, true, |_| ());
        let mut path = path(2, &watched);
        let run = |path: &mut AudioPath, from: usize| -> Vec<DspMeters> {
            (from..from + 50)
                .filter_map(|i| {
                    path.process(&noise(CHUNK, 2, i as u32 + 1), ts(i), DELAY_US, 0);
                    path.take_meters()
                })
                .collect()
        };
        assert!(run(&mut path, 0).is_empty());

        watched.dsp_meters = true;
        path.configure(&watched);
        let readings = run(&mut path, 50);
        // Ten to fifteen per second.
        assert!((10..=15).contains(&readings.len()), "{}", readings.len());
        for reading in &readings {
            assert!(reading.spectrum.is_some());
            assert!(reading.meters.output_peak_db > -30.0);
        }
        // They belong to the end of a chunk, when that is heard.
        let heard = DELAY_US - 5_146;
        assert!(readings
            .iter()
            .all(|r| (r.playout_us - heard) % 20_000 == 0));
        assert!(readings[0].playout_us > ts(50) + heard);

        watched.dsp_meters = false;
        path.configure(&watched);
        assert!(run(&mut path, 100).is_empty());
    }

    #[test]
    fn a_new_stream_or_chain_is_measured_as_well() {
        let mut watched = settings(1, true, |_| ());
        watched.dsp_meters = true;
        let mut path = path(1, &watched);
        path.set_format(SampleFormat::new(44_100, 16, 1));
        let measured = (0..10).any(|i| {
            path.process(&noise(882, 1, i as u32 + 1), ts(i), DELAY_US, 0);
            path.take_meters().is_some_and(|m| m.spectrum.is_some())
        });
        assert!(measured);
    }

    #[test]
    fn servers_without_processing_get_no_report() {
        let mut path = path(2, &ServerSettings::default());
        assert_eq!(path.take_report(), None);
    }

    /// Otherwise a compressor would change the sound with the volume.
    #[test]
    fn the_volume_comes_last() {
        let loud = |volume| {
            let mut s = settings(1, true, |s| {
                s.limiter.enabled = true;
                s.limiter.drive_db = 12.0;
            });
            s.volume = volume;
            let mut path = path(2, &s);
            let mut out = Vec::new();
            for i in 0..50 {
                let chunk: Vec<i16> = noise(CHUNK, 2, i as u32 + 1)
                    .iter()
                    .map(|x| x * 3)
                    .collect();
                out = path.process(&chunk, ts(i), 0, 0).pop().unwrap().1;
            }
            out.iter()
                .map(|x| f64::from(*x).powi(2))
                .sum::<f64>()
                .sqrt()
        };
        let ratio = loud(50) / loud(100);
        let expected = f64::from(SoftVolume::target_gain(50, false));
        assert!((ratio - expected).abs() < 0.001, "{ratio}");
    }

    #[test]
    fn untouched_audio_is_bit_exact() {
        let mut path = path(2, &settings(1, false, |_| ()));
        let mut chunk = noise(CHUNK, 2, 5);
        chunk[..4].copy_from_slice(&[i16::MIN, i16::MAX, -1, 1]);
        assert_eq!(path.process(&chunk, 0, 0, 0), [(0, chunk)]);
    }

    #[test]
    fn soft_volume_curve_endpoints() {
        assert_eq!(SoftVolume::target_gain(100, false), 1.0);
        assert_eq!(SoftVolume::target_gain(0, false), 0.0);
        assert_eq!(SoftVolume::target_gain(80, true), 0.0);
        let half = SoftVolume::target_gain(50, false);
        assert!(
            (0.2..0.3).contains(&half),
            "50% should be about -12 dB, got {half}"
        );
    }

    #[test]
    fn soft_volume_ramps_instead_of_jumping() {
        let mut vol = SoftVolume::default();
        let mut first = vec![10_000f32; 8];
        vol.apply(&mut first, 2, 100, false);
        assert!(first.iter().all(|s| *s == 10_000.0));

        // Mute: gain ramps down across the chunk and ends at silence.
        let mut chunk = vec![10_000f32; 8];
        vol.apply(&mut chunk, 2, 100, true);
        assert!(chunk[0] > 0.0 && chunk[0] < 10_000.0);
        assert_eq!(chunk[6], 0.0);
        assert_eq!(chunk[7], 0.0);
        for pair in chunk.chunks(2).collect::<Vec<_>>().windows(2) {
            assert!(pair[1][0] <= pair[0][0]);
        }

        // Stays muted afterwards.
        let mut next = vec![10_000f32; 8];
        vol.apply(&mut next, 2, 100, true);
        assert!(next.iter().all(|s| *s == 0.0));
    }
}
