//! `ServerSettings` — volume, mute, buffer, and EQ configuration pushed by the server.

use crate::wire::{WireRead, WireWrite};
use serde::{Deserialize, Serialize};
use sonium_common::config::{PtpProfile, PtpTransport, SyncMode};
use sonium_common::error::Result;

/// Type of biquad filter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterType {
    /// Peaking EQ (bell filter)
    Peaking,
    /// High-pass filter
    HighPass,
    /// Low-pass filter
    LowPass,
    /// Low-shelf filter
    LowShelf,
    /// High-shelf filter
    HighShelf,
    /// Notch filter
    Notch,
}

/// A single biquad EQ band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct EqBand {
    /// Type of filter.
    pub filter_type: FilterType,
    /// Centre or cutoff frequency in Hz.
    pub freq_hz: u32,
    /// Gain in dB (only for Peaking filters).
    pub gain_db: f32,
    /// Quality factor (bandwidth)
    pub q: f32,
    /// HPF/LPF slope in dB/octave. Values above 12 dB/oct are implemented by
    /// cascading biquad sections on the client.
    #[serde(default = "default_slope")]
    pub slope_db_per_oct: u16,
    /// Whether this band is active
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_slope() -> u16 {
    12
}

fn default_true() -> bool {
    true
}

/// Version of the system-clock contract on the Unix presentation timeline.
pub const SYSTEM_CLOCK_VERSION: u8 = 1;

/// The verified PTP reference used for a single Unix presentation timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtpTimeline {
    pub domain: u8,
    pub profile: PtpProfile,
    pub transport: PtpTransport,
    pub grandmaster: String,
    pub gm_time_base: u16,
    /// UTC offset advertised by a PTP-timescale GM, or None for explicitly
    /// UTC-disciplined arbitrary timescale.
    pub utc_offset: Option<i16>,
}

/// Initial settings for a negotiated Unix presentation generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentationClockV1 {
    pub version: u8,
    pub generation: String,
    pub mode: SyncMode,
    pub group_servo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_ssrc: Option<u32>,
}

/// Dynamic playback settings pushed by the server to a specific client.
///
/// The server sends this message immediately after accepting a [`super::Hello`]
/// and can re-send it at any time to update the client's playback configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ServerSettings {
    /// Requested jitter buffer size in milliseconds.
    pub buffer_ms: i32,
    /// Requested local output-device prefill in milliseconds (`0` = client derives it).
    #[serde(default)]
    pub output_prefill_ms: u32,
    /// Additional client-specific latency offset in milliseconds
    /// (positive = play later, useful to compensate for Bluetooth delay).
    pub latency: i32,
    /// Playback volume (0 – 100).
    pub volume: u8,
    /// Whether the client should mute its output.
    pub muted: bool,
    /// Optional per-client EQ bands (empty = flat, no DSP).
    #[serde(default)]
    pub eq_bands: Vec<EqBand>,
    /// Whether the EQ is enabled.
    #[serde(default)]
    pub eq_enabled: bool,
    /// Whether the client should stream diagnostic health reports to server.
    #[serde(default)]
    pub observability_enabled: bool,
    /// Active media transport mode ("tcp", "rtp_udp", "quic_dgram").
    /// Empty string means TCP (backward-compatible default).
    #[serde(default)]
    pub transport_mode: String,
    /// Server UDP port for RTP/UDP media delivery (`0` = not available).
    #[serde(default)]
    pub server_udp_port: u16,
    /// Sent in initial settings by a server with a verified system clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_clock_version: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ptp_clock: Option<PtpTimeline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation_clock: Option<PresentationClockV1>,
    /// Initial server capability to receive extended client health reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_report_version: Option<u8>,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            buffer_ms: 1000,
            output_prefill_ms: 0,
            latency: 0,
            volume: 100,
            muted: false,
            eq_bands: vec![],
            eq_enabled: false,
            observability_enabled: false,
            transport_mode: String::new(),
            server_udp_port: 0,
            system_clock_version: None,
            ptp_clock: None,
            presentation_clock: None,
            health_report_version: None,
        }
    }
}

impl ServerSettings {
    /// Deserialise from a wire payload slice.
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = WireRead::new(payload);
        let json = r.read_str()?;
        serde_json::from_str(&json)
            .map_err(|e| sonium_common::SoniumError::Protocol(format!("ServerSettings JSON: {e}")))
    }

    /// Serialise to a wire payload.
    pub fn encode(&self) -> Vec<u8> {
        let json = serde_json::to_string(self).unwrap_or_default();
        let mut w = WireWrite::with_capacity(4 + json.len());
        w.write_str(&json);
        w.finish()
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_contract_is_optional_on_the_wire() {
        let legacy = ServerSettings::default();
        assert_eq!(legacy.system_clock_version, None);
        let decoded = ServerSettings::decode(&legacy.encode()).unwrap();
        assert_eq!(decoded.system_clock_version, None);
        let settings = ServerSettings {
            system_clock_version: Some(SYSTEM_CLOCK_VERSION),
            ..legacy
        };
        let decoded = ServerSettings::decode(&settings.encode()).unwrap();
        assert_eq!(decoded.system_clock_version, Some(1));
    }

    #[test]
    fn optional_ptp_identity_round_trips_in_server_settings() {
        let settings = ServerSettings {
            system_clock_version: Some(SYSTEM_CLOCK_VERSION),
            ptp_clock: Some(PtpTimeline {
                domain: 7,
                profile: PtpProfile::Default,
                transport: PtpTransport::Udp4,
                grandmaster: "020000.fffe.000002".into(),
                gm_time_base: 0,
                utc_offset: Some(37),
            }),
            ..Default::default()
        };
        assert_eq!(
            ServerSettings::decode(&settings.encode()).unwrap(),
            settings
        );
        assert_eq!(
            ServerSettings::decode(&ServerSettings::default().encode())
                .unwrap()
                .ptp_clock,
            None
        );
    }

    #[test]
    fn default_round_trip() {
        let orig = ServerSettings::default();
        let decoded = ServerSettings::decode(&orig.encode()).unwrap();
        assert_eq!(decoded, orig);
    }

    #[test]
    fn muted_round_trip() {
        let msg = ServerSettings {
            volume: 0,
            muted: true,
            ..Default::default()
        };
        let decoded = ServerSettings::decode(&msg.encode()).unwrap();
        assert!(decoded.muted);
        assert_eq!(decoded.volume, 0);
    }

    #[test]
    fn latency_offset_round_trip() {
        let msg = ServerSettings {
            latency: 150,
            ..Default::default()
        };
        let decoded = ServerSettings::decode(&msg.encode()).unwrap();
        assert_eq!(decoded.latency, 150);
    }

    #[test]
    fn invalid_json_returns_error() {
        let mut w = WireWrite::new();
        w.write_str("{{broken");
        assert!(ServerSettings::decode(&w.finish()).is_err());
    }

    #[test]
    fn transport_fields_round_trip() {
        let msg = ServerSettings {
            transport_mode: "rtp_udp".into(),
            server_udp_port: 1711,
            ..Default::default()
        };
        let decoded = ServerSettings::decode(&msg.encode()).unwrap();
        assert_eq!(decoded.transport_mode, "rtp_udp");
        assert_eq!(decoded.server_udp_port, 1711);
    }

    #[test]
    fn transport_fields_default_to_empty_when_absent() {
        // JSON without transport fields must decode with defaults (backward compat).
        let json = r#"{"buffer_ms":1000,"latency":0,"volume":100,"muted":false}"#;
        let mut w = WireWrite::new();
        w.write_str(json);
        let decoded = ServerSettings::decode(&w.finish()).unwrap();
        assert_eq!(decoded.transport_mode, "");
        assert_eq!(decoded.server_udp_port, 0);
        assert_eq!(decoded.output_prefill_ms, 0);
    }

    #[test]
    fn output_prefill_round_trip() {
        let msg = ServerSettings {
            output_prefill_ms: 280,
            ..Default::default()
        };
        let decoded = ServerSettings::decode(&msg.encode()).unwrap();
        assert_eq!(decoded.output_prefill_ms, 280);
    }
}
