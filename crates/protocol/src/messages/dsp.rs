//! Speaker processing: the configuration a client gets and what it reports back.
//!
//! The server only sends a [`DspConfig`] to clients that announced [`DSP_VERSION`] in their
//! `Hello`, and a client only sends a [`DspReport`] after it got a configuration. Older peers
//! therefore never see a message they do not know.

use crate::wire::{WireRead, WireWrite};
use serde::{Deserialize, Serialize};
use sonium_common::error::Result;
pub use sonium_dsp::DspSettings;
use sonium_dsp::{Meters, Spectrum};

/// Version of the speaker processing this build supports, announced in `Hello`.
pub const DSP_VERSION: u32 = 1;

/// Part of [`super::ServerSettings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DspConfig {
    /// Changes with every new configuration. The client repeats it in its report.
    pub revision: u64,
    pub enabled: bool,
    /// Left out while disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<DspSettings>,
}

/// What the processing of a client does to the timing.
///
/// Sent whenever one of these values changes. The client already plays `latency_us` earlier, so
/// it is in sync by itself; the server makes sure that the buffer of the stream leaves enough
/// time for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DspReport {
    /// Revision of the [`DspConfig`] in use.
    pub revision: u64,
    /// The audio goes through the processing.
    pub active: bool,
    /// Delay of the processing. Zero while inactive.
    pub latency_us: u32,
    pub sample_rate: u32,
    /// Why an enabled configuration is not active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DspReport {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let json = WireRead::new(payload).read_str()?;
        serde_json::from_str(&json)
            .map_err(|e| sonium_common::SoniumError::Protocol(format!("DspReport JSON: {e}")))
    }

    pub fn encode(&self) -> Vec<u8> {
        let json = serde_json::to_string(self).unwrap_or_default();
        let mut w = WireWrite::with_capacity(4 + json.len());
        w.write_str(&json);
        w.finish()
    }
}

/// Levels and spectra of the speaker processing at one moment.
///
/// Sent about twelve times a second, but only while [`super::ServerSettings::dsp_meters`] is set.
/// They share a possibly slow connection with the audio, so the spectra take one byte per point.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DspMeters {
    /// Server time at which the audio they describe is heard.
    pub playout_us: i64,
    pub meters: Meters,
    pub spectrum: Option<Spectrum>,
}

/// Lowest level that one byte can express, in steps of half a dB.
const SPECTRUM_FLOOR_DB: f32 = -100.0;

#[derive(Serialize, Deserialize)]
struct MetersJson {
    meters: Meters,
    correlation: Option<f32>,
}

impl DspMeters {
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = WireRead::new(payload);
        let playout_us = r.read_i64()?;
        let json: MetersJson = serde_json::from_str(&r.read_str()?)
            .map_err(|e| sonium_common::SoniumError::Protocol(format!("DspMeters JSON: {e}")))?;
        let points = usize::from(r.read_u16()?);
        let spectrum = if points == 0 {
            None
        } else {
            let mut levels = || -> Result<Vec<f32>> {
                let bytes = r.read_slice(points)?;
                Ok(bytes
                    .iter()
                    .map(|b| SPECTRUM_FLOOR_DB + f32::from(*b) / 2.0)
                    .collect())
            };
            Some(Spectrum {
                agc_input: levels()?,
                input: levels()?,
                eq_output: levels()?,
                multiband_output: levels()?,
                limiter_input: levels()?,
                mid: levels()?,
                side: levels()?,
                output: levels()?,
                correlation: json.correlation,
            })
        };
        Ok(Self {
            playout_us,
            meters: json.meters,
            spectrum,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let round = |x: f32| (x * 10.0).round() / 10.0;
        let m = &self.meters;
        let json = serde_json::to_string(&MetersJson {
            meters: Meters {
                input_peak_db: round(m.input_peak_db),
                output_peak_db: round(m.output_peak_db),
                momentary_lufs: round(m.momentary_lufs),
                short_term_lufs: round(m.short_term_lufs),
                agc_gain_db: round(m.agc_gain_db),
                eq_change_db: m.eq_change_db.iter().copied().map(round).collect(),
                eq_level_db: m.eq_level_db.iter().copied().map(round).collect(),
                band_reduction_db: m.band_reduction_db.map(round),
                limiter_reduction_db: round(m.limiter_reduction_db),
            },
            correlation: self
                .spectrum
                .as_ref()
                .and_then(|s| s.correlation)
                .map(|c| (c * 100.0).round() / 100.0),
        })
        .unwrap_or_default();
        let mut w = WireWrite::with_capacity(json.len() + 1_024);
        w.write_i64(self.playout_us);
        w.write_str(&json);
        let Some(s) = &self.spectrum else {
            w.write_u16(0);
            return w.finish();
        };
        w.write_u16(s.input.len() as u16);
        for levels in [
            &s.agc_input,
            &s.input,
            &s.eq_output,
            &s.multiband_output,
            &s.limiter_input,
            &s.mid,
            &s.side,
            &s.output,
        ] {
            debug_assert_eq!(levels.len(), s.input.len());
            let bytes: Vec<u8> = levels
                .iter()
                // The conversion saturates.
                .map(|db| ((db - SPECTRUM_FLOOR_DB) * 2.0).round() as u8)
                .collect();
            w.write_raw(&bytes);
        }
        w.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::HEADER_SIZE;
    use crate::messages::{Message, ServerSettings};
    use crate::MessageHeader;

    #[test]
    fn report_round_trip() {
        let report = DspReport {
            revision: 7,
            active: true,
            latency_us: 5_146,
            sample_rate: 48_000,
            error: None,
        };
        let wire = Message::DspReport(report.clone()).encode();
        let header = MessageHeader::from_bytes(wire[..HEADER_SIZE].try_into().unwrap()).unwrap();
        let Message::DspReport(decoded) =
            Message::from_payload(&header, &wire[HEADER_SIZE..]).unwrap()
        else {
            panic!("another message");
        };
        assert_eq!(decoded, report);
    }

    #[test]
    fn a_full_configuration_fits_into_server_settings() {
        let mut settings = DspSettings::default();
        settings.eq.bands = vec![Default::default(); sonium_dsp::MAX_EQ_BANDS];
        let sent = ServerSettings {
            dsp: Some(DspConfig {
                revision: 1,
                enabled: true,
                settings: Some(settings),
            }),
            dsp_reserve_ms: 6,
            ..Default::default()
        };
        let payload = sent.encode();
        assert!(payload.len() < 16 * 1024, "{}", payload.len());
        assert_eq!(ServerSettings::decode(&payload).unwrap(), sent);
    }

    #[test]
    fn meters_round_trip_in_a_small_message() {
        let mut chain = sonium_dsp::Chain::new(48_000, DspSettings::default());
        chain.analyze(true);
        for with_sound in [false, true] {
            let mut audio: Vec<f32> = (0..96_000)
                .map(|i| ((i / 2) as f32 * 0.13).sin() * if with_sound { 0.5 } else { 0.0 })
                .collect();
            chain.process(&mut audio);
            let sent = DspMeters {
                playout_us: 1_700_000_000_123_456,
                meters: chain.take_meters(),
                spectrum: chain.spectrum(),
            };
            let wire = Message::DspMeters(Box::new(sent.clone())).encode();
            assert!(wire.len() < 2_048, "{}", wire.len());
            let header =
                MessageHeader::from_bytes(wire[..HEADER_SIZE].try_into().unwrap()).unwrap();
            let Message::DspMeters(got) =
                Message::from_payload(&header, &wire[HEADER_SIZE..]).unwrap()
            else {
                panic!("another message");
            };
            assert_eq!(got.playout_us, sent.playout_us);
            assert!((got.meters.output_peak_db - sent.meters.output_peak_db).abs() <= 0.051);
            let (got, sent) = (got.spectrum.unwrap(), sent.spectrum.unwrap());
            assert_eq!(got.correlation.is_some(), with_sound);
            for (a, b) in [(&got.input, &sent.input), (&got.side, &sent.side)] {
                assert_eq!(a.len(), sonium_dsp::SPECTRUM_BANDS);
                for (a, b) in a.iter().zip(b) {
                    assert!((a - b).abs() <= 0.251, "{a} {b}");
                }
            }
        }
        let plain = DspMeters {
            spectrum: None,
            ..Default::default()
        };
        assert_eq!(DspMeters::decode(&plain.encode()).unwrap().spectrum, None);
        assert!(DspMeters::decode(&plain.encode()[..9]).is_err());
    }

    #[test]
    fn servers_without_processing_send_no_configuration() {
        let json = String::from_utf8_lossy(&ServerSettings::default().encode()).into_owned();
        assert!(!json.contains("\"dsp\""), "{json}");
    }
}
