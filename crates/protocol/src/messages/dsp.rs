//! Speaker processing: the configuration a client gets and what it reports back.
//!
//! The server only sends a [`DspConfig`] to clients that announced [`DSP_VERSION`] in their
//! `Hello`, and a client only sends a [`DspReport`] after it got a configuration. Older peers
//! therefore never see a message they do not know.

use crate::wire::{WireRead, WireWrite};
use serde::{Deserialize, Serialize};
use sonium_common::error::Result;
pub use sonium_dsp::DspSettings;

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
    fn servers_without_processing_send_no_configuration() {
        let json = String::from_utf8_lossy(&ServerSettings::default().encode()).into_owned();
        assert!(!json.contains("\"dsp\""), "{json}");
    }
}
