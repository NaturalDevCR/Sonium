//! Clock references and scheduling time for Sonium playback.
//!
//! [`NtpTimeSource`] adapts the native Sonium exchange to the clock interface.
//! Reference time and local monotonic time are distinct from the GroupSync
//! adjusted reading used by the playback scheduler.
//!
//! ```rust
//! use sonium_sync::{NtpTimeSource, TimeSource};
//!
//! let source: Box<dyn TimeSource> = Box::new(NtpTimeSource::new());
//! let reading = source.reference_now().unwrap();
//! let server_now_us = reading.reference.as_unix_micros();
//! ```

use std::time::Instant;

use crate::time_provider::now_us;
use crate::TimeProvider;

/// A point on the server's presentation timeline, in signed Unix/POSIX
/// microseconds. Wire timestamps retain their existing split representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PresentationTimestamp(i64);

impl PresentationTimestamp {
    pub const fn from_unix_micros(micros: i64) -> Self {
        Self(micros)
    }

    pub const fn as_unix_micros(self) -> i64 {
        self.0
    }
}

/// A presentation reference reading with its nearby local monotonic sample.
/// The monotonic value is meaningful only on the host that captured it.
#[derive(Debug, Clone, Copy)]
pub struct ClockReading {
    pub reference: PresentationTimestamp,
    pub monotonic: Instant,
}

/// Status of the mapping to the server reference clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClockState {
    /// The provider does not expose reference diagnostics.
    #[default]
    Unknown,
    Acquiring,
    /// A shared clock or a native estimate backed by a recent accepted probe.
    Synchronized,
    Stale,
    Holdover,
    Discontinuous,
}

/// A coherent diagnostic reading. Collect it outside the audio callback.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClockSnapshot {
    pub state: ClockState,
    /// Signed reference offset (server − local), without GroupSync.
    pub offset_us: Option<i64>,
    /// Estimated relative rate (server − local), in parts per million.
    pub relative_drift_ppm: Option<f64>,
    /// Kalman model dispersion, in microseconds. Path asymmetry is unobserved.
    pub offset_std_dev_us: Option<f64>,
    /// Estimated upper error bound when the provider can obtain one.
    pub uncertainty_us: Option<u64>,
    /// Local monotonic time of the last accepted synchronization observation.
    pub last_sync: Option<Instant>,
}

/// A pluggable clock source that translates local time to server time.
pub trait TimeSource: Send + Sync {
    /// Estimate of the server reference time paired with local monotonic time.
    /// Playback corrections such as GroupSync are excluded from this read.
    /// `None` means the source does not supply an independent reference read.
    fn reference_now(&self) -> Option<ClockReading> {
        None
    }

    /// Current playback scheduling time in Unix microseconds, including
    /// the existing GroupSync adjustment in native mode.
    fn now_server_us(&self) -> i64;

    /// Clock diagnostics for monitoring, which may acquire a lock.
    fn snapshot(&self) -> ClockSnapshot {
        ClockSnapshot::default()
    }

    /// Whether a mapping is currently available and fresh.
    fn is_locked(&self) -> bool;

    /// A short human-readable name.
    fn name(&self) -> &'static str;
}

/// Native Sonium NTP-like clock source backed by [`TimeProvider`].
pub struct NtpTimeSource {
    provider: TimeProvider,
}

impl NtpTimeSource {
    /// Create a new source with a zeroed offset (not yet synced).
    pub fn new() -> Self {
        Self::with_shared_clock(false)
    }

    /// Bypass network estimation when the client and server share the OS clock.
    pub fn with_shared_clock(on_server: bool) -> Self {
        let provider = TimeProvider::new();
        provider.set_on_server(on_server);
        Self { provider }
    }

    /// Access the estimator to feed RTT measurements into it.
    pub fn provider(&self) -> &TimeProvider {
        &self.provider
    }

    fn reference_at(&self, local_us: i64, monotonic: Instant) -> ClockReading {
        let reference_us = local_us.saturating_add(self.provider.offset_us());
        ClockReading {
            reference: PresentationTimestamp::from_unix_micros(reference_us),
            monotonic,
        }
    }
}

impl Default for NtpTimeSource {
    fn default() -> Self {
        Self::new()
    }
}

impl TimeSource for NtpTimeSource {
    /// Before the first accepted probe, the reading uses the local wall clock.
    /// Check [`TimeSource::snapshot`] for acquisition and staleness.
    fn reference_now(&self) -> Option<ClockReading> {
        let monotonic = Instant::now();
        Some(self.reference_at(now_us(), monotonic))
    }

    /// The native scheduler continues using the current estimate when stale.
    fn now_server_us(&self) -> i64 {
        self.provider.to_server_time(now_us())
    }

    fn snapshot(&self) -> ClockSnapshot {
        self.provider.snapshot_at(Instant::now())
    }

    fn is_locked(&self) -> bool {
        !self.provider.is_stale()
    }

    fn name(&self) -> &'static str {
        "ntp-like"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntp_source_unlocked_before_sync() {
        let src = NtpTimeSource::new();
        assert!(!src.is_locked());
    }

    #[test]
    fn ntp_source_locked_after_update() {
        let src = NtpTimeSource::new();
        src.provider().update(0, 10_000, 5_000);
        assert!(src.is_locked());
    }

    #[test]
    fn ntp_source_now_is_positive() {
        let src = NtpTimeSource::new();
        assert!(src.now_server_us() > 0);
    }

    #[test]
    fn ntp_source_name() {
        assert_eq!(NtpTimeSource::new().name(), "ntp-like");
    }

    #[test]
    fn trait_object_works() {
        let src: Box<dyn TimeSource> = Box::new(NtpTimeSource::new());
        assert!(src.now_server_us() > 0);
    }

    #[test]
    fn legacy_source_can_report_scheduling_time_without_reference_diagnostics() {
        struct LegacySource;

        impl TimeSource for LegacySource {
            fn now_server_us(&self) -> i64 {
                1_000_000
            }

            fn is_locked(&self) -> bool {
                true
            }

            fn name(&self) -> &'static str {
                "legacy"
            }
        }

        let src: &dyn TimeSource = &LegacySource;
        assert_eq!(src.now_server_us(), 1_000_000);
        assert!(src.reference_now().is_none());
        assert_eq!(src.snapshot().state, ClockState::Unknown);
    }

    #[test]
    fn reference_reading_excludes_the_group_playback_correction() {
        let src = NtpTimeSource::new();
        src.provider().update(0, 4_000, 10_000);
        src.provider().set_group_offset(-2_000);
        let sampled_at = std::time::Instant::now();

        let reading = src.reference_at(100_000, sampled_at);
        assert_eq!(reading.monotonic, sampled_at);
        assert_eq!(reading.reference.as_unix_micros(), 107_999);
        assert_eq!(src.provider().to_server_time(100_000), 105_999);
        assert_eq!(src.snapshot().offset_us, Some(7_999));
    }

    #[test]
    fn shared_clock_is_ready_without_claiming_a_probe() {
        let src = NtpTimeSource::with_shared_clock(true);
        src.provider().update(0, 4_000, 10_000);
        assert!(src.is_locked());
        let snapshot = src.snapshot();
        assert_eq!(snapshot.state, ClockState::Synchronized);
        assert_eq!(snapshot.offset_us, Some(0));
        assert_eq!(snapshot.last_sync, None);
        assert_eq!(snapshot.offset_std_dev_us, None);
    }
}
