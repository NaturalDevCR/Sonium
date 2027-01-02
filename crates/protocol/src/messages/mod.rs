pub mod announcement;
pub mod client_info;
pub mod codec_header;
pub mod dsp;
pub mod error;
pub mod group_sync;
pub mod health_report;
pub mod hello;
pub mod server_settings;
pub mod time;
pub mod wire_chunk;

pub use client_info::ClientInfo;
pub use codec_header::CodecHeader;
pub use dsp::{DspConfig, DspMeters, DspReport, DspSettings, DSP_VERSION};
pub use error::ErrorMsg;
pub use group_sync::GroupSync;
pub use health_report::{jitter_warning_ms, low_buffer_warning_ms, AudioHealthState, HealthReport};
pub use hello::Hello;
pub use server_settings::{EqBand, FilterType, ServerSettings};
pub use time::TimeMsg;
pub use wire_chunk::WireChunk;

use crate::header::{MessageHeader, MessageType, HEADER_SIZE};
use sonium_common::SoniumError;

/// A fully parsed message including its decoded payload.
#[derive(Debug, Clone)]
pub enum Message {
    AnnouncementControl(AnnouncementControlV1),
    Hello(Hello),
    ServerSettings(ServerSettings),
    ClientInfo(ClientInfo),
    CodecHeader(CodecHeader),
    WireChunk(WireChunk),
    Time(TimeMsg),
    Error(ErrorMsg),
    HealthReport(HealthReport),
    GroupSync(GroupSync),
    DspReport(DspReport),
    /// Boxed: much larger than the others.
    DspMeters(Box<DspMeters>),
}

impl Message {
    pub fn message_type(&self) -> MessageType {
        match self {
            Self::AnnouncementControl(_) => MessageType::AnnouncementControl,
            Self::Hello(_) => MessageType::Hello,
            Self::ServerSettings(_) => MessageType::ServerSettings,
            Self::ClientInfo(_) => MessageType::ClientInfo,
            Self::CodecHeader(_) => MessageType::CodecHeader,
            Self::WireChunk(_) => MessageType::WireChunk,
            Self::Time(_) => MessageType::Time,
            Self::Error(_) => MessageType::ErrorMsg,
            Self::HealthReport(_) => MessageType::HealthReport,
            Self::GroupSync(_) => MessageType::GroupSync,
            Self::DspReport(_) => MessageType::DspReport,
            Self::DspMeters(_) => MessageType::DspMeters,
        }
    }

    /// Deserialize a message given a parsed header and its raw payload bytes.
    pub fn from_payload(hdr: &MessageHeader, payload: &[u8]) -> sonium_common::error::Result<Self> {
        match hdr.msg_type {
            MessageType::AnnouncementControl => Ok(Self::AnnouncementControl(
                AnnouncementControlV1::decode(payload)?,
            )),
            MessageType::Hello => Ok(Self::Hello(Hello::decode(payload)?)),
            MessageType::ServerSettings => {
                Ok(Self::ServerSettings(ServerSettings::decode(payload)?))
            }
            MessageType::ClientInfo => Ok(Self::ClientInfo(ClientInfo::decode(payload)?)),
            MessageType::CodecHeader => Ok(Self::CodecHeader(CodecHeader::decode(payload)?)),
            MessageType::WireChunk => Ok(Self::WireChunk(WireChunk::decode(payload)?)),
            MessageType::Time => Ok(Self::Time(TimeMsg::decode(payload)?)),
            MessageType::ErrorMsg => Ok(Self::Error(ErrorMsg::decode(payload)?)),
            MessageType::HealthReport => Ok(Self::HealthReport(HealthReport::decode(payload)?)),
            MessageType::GroupSync => Ok(Self::GroupSync(GroupSync::decode(payload)?)),
            MessageType::DspReport => Ok(Self::DspReport(DspReport::decode(payload)?)),
            MessageType::DspMeters => Ok(Self::DspMeters(Box::new(DspMeters::decode(payload)?))),
            MessageType::Base => Err(SoniumError::Protocol("base message unsupported".into())),
        }
    }

    /// Serialize to wire bytes: header + payload.
    pub fn encode(&self) -> Vec<u8> {
        let payload = self.encode_payload();
        let hdr = MessageHeader::new(self.message_type(), payload.len() as u32);
        let mut out = Vec::with_capacity(HEADER_SIZE + payload.len());
        out.extend_from_slice(&hdr.to_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Serialize to wire bytes with explicit timestamp and id fields.
    pub fn encode_with_header(&self, mut hdr: MessageHeader) -> Vec<u8> {
        let payload = self.encode_payload();
        hdr.payload_size = payload.len() as u32;
        let mut out = Vec::with_capacity(HEADER_SIZE + payload.len());
        out.extend_from_slice(&hdr.to_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn encode_payload(&self) -> Vec<u8> {
        match self {
            Self::AnnouncementControl(m) => m.encode(),
            Self::Hello(m) => m.encode(),
            Self::ServerSettings(m) => m.encode(),
            Self::ClientInfo(m) => m.encode(),
            Self::CodecHeader(m) => m.encode(),
            Self::WireChunk(m) => m.encode(),
            Self::Time(m) => m.encode(),
            Self::Error(m) => m.encode(),
            Self::HealthReport(m) => m.encode(),
            Self::GroupSync(m) => m.encode(),
            Self::DspReport(m) => m.encode(),
            Self::DspMeters(m) => m.encode(),
        }
    }
}
pub use announcement::{
    AnnouncementControlV1, AnnouncementDuckingV1, AnnouncementIntentMetadataV1,
    AnnouncementLifecycle, AnnouncementPriorityV1, AnnouncementResumeV1,
};
