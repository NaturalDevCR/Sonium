//! # sonium-sync
//!
//! Clock synchronization and jitter buffering for multiroom audio.
//!
//! ## Key types
//!
//! - [`TimeProvider`] — native NTP-like offset and drift estimator.
//! - [`TimeSource`] — server reference readings, scheduling time and diagnostics.
//! - [`SyncBuffer`] — jitter buffer that releases PCM chunks at their scheduled playout time.
//! - [`PcmChunk`] — a decoded audio chunk with its playout timestamp.

pub mod buffer;
pub mod external_clock;
#[cfg(any(target_os = "linux", test))]
mod phc;
pub mod playout_histogram;
#[cfg(any(target_os = "linux", test))]
mod ptp;
pub mod recovery;
pub mod system_clock;
pub mod time_provider;
pub mod time_source;

pub use buffer::{DriftCorrector, PcmChunk, SyncBuffer};
pub use playout_histogram::PlayoutErrorTracker;
pub use time_provider::TimeProvider;
pub use time_source::{
    ClockReading, ClockSnapshot, ClockState, NtpTimeSource, PresentationTimestamp, TimeSource,
};
