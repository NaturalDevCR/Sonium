//! Verify compatibility and alignment with the server's system-clock timeline.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use sonium_protocol::messages::{PtpTimeline, SYSTEM_CLOCK_VERSION};

const MAX_SKEW_US: i64 = 20_000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Local monotonic coordinates for mapping native probes to a foreign timeline.
/// The callback and the session use the same coordinates and probe deadline.
pub(crate) struct NativeBridge {
    anchor: Instant,
    unix_anchor_us: i64,
    last_probe_us: AtomicI64,
    enabled_at_us: AtomicI64,
    retired: AtomicBool,
    offset_us: AtomicI64,
}

impl NativeBridge {
    pub(crate) fn new() -> Self {
        Self {
            anchor: Instant::now(),
            unix_anchor_us: sonium_sync::time_provider::now_us(),
            last_probe_us: AtomicI64::new(-1),
            enabled_at_us: AtomicI64::new(-1),
            retired: AtomicBool::new(false),
            offset_us: AtomicI64::new(0),
        }
    }

    pub(crate) fn enable(&self) {
        self.enabled_at_us
            .store(self.elapsed_us(), Ordering::Relaxed);
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled_at_us.load(Ordering::Relaxed) >= 0
    }

    pub(crate) fn local_now_us(&self) -> i64 {
        if self.enabled() {
            self.unix_anchor_us.saturating_add(self.elapsed_us())
        } else {
            sonium_sync::time_provider::now_us()
        }
    }

    pub(crate) fn ready(&self) -> bool {
        !self.retired.load(Ordering::Relaxed)
            && (!self.enabled() || self.presentation_now_us().is_some())
    }

    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
    }

    pub(crate) fn presentation_now_us(&self) -> Option<i64> {
        let elapsed = self.elapsed_us();
        let last = self.last_probe_us.load(Ordering::Acquire);
        (last >= 0 && elapsed - last <= SystemPeer::timeout_us()).then(|| {
            self.unix_anchor_us
                .saturating_add(elapsed)
                .saturating_add(self.offset_us.load(Ordering::Relaxed))
        })
    }

    pub(crate) fn applied_offset_us(&self) -> i64 {
        self.offset_us.load(Ordering::Relaxed)
    }

    pub(crate) fn expired(&self) -> bool {
        self.expired_at(self.elapsed_us())
    }

    fn expired_at(&self, elapsed_us: i64) -> bool {
        let enabled_at = self.enabled_at_us.load(Ordering::Relaxed);
        let last = self.last_probe_us.load(Ordering::Acquire).max(enabled_at);
        last >= 0 && elapsed_us - last > SystemPeer::timeout_us()
    }

    pub(crate) fn record_probe(&self, offset_us: i64) -> bool {
        let elapsed = self.elapsed_us();
        if self.expired_at(elapsed) {
            return false;
        }
        self.offset_us.store(offset_us, Ordering::Relaxed);
        self.last_probe_us.store(elapsed, Ordering::Release);
        true
    }

    fn elapsed_us(&self) -> i64 {
        self.anchor
            .elapsed()
            .as_micros()
            .try_into()
            .unwrap_or(i64::MAX)
    }
}

pub(crate) struct SystemPeer {
    connected_at: Instant,
    ptp_clock: Option<PtpTimeline>,
    advertised: AtomicBool,
    last_verified_us: AtomicI64,
    uncertainty_us: AtomicI64,
}

impl SystemPeer {
    pub(crate) fn new(connected_at: Instant, ptp_clock: Option<PtpTimeline>) -> Self {
        Self {
            connected_at,
            ptp_clock,
            advertised: AtomicBool::new(false),
            last_verified_us: AtomicI64::new(-1),
            uncertainty_us: AtomicI64::new(0),
        }
    }

    pub(crate) fn accept_settings(
        &self,
        version: Option<u8>,
        ptp_clock: Option<&PtpTimeline>,
    ) -> anyhow::Result<()> {
        if (version.is_some() || ptp_clock.is_some()) && self.ptp_clock.is_some() {
            anyhow::ensure!(
                self.ptp_clock.as_ref() == ptp_clock,
                "server PTP domain, grandmaster, or clock parameters are incompatible"
            );
        }
        match version {
            Some(SYSTEM_CLOCK_VERSION) => self.advertised.store(true, Ordering::Relaxed),
            // Subsequent settings updates carry only playback options.
            None if self.advertised.load(Ordering::Relaxed) => {}
            _ => anyhow::bail!("server did not advertise the compatible system-clock timeline"),
        }
        Ok(())
    }

    pub(crate) fn is_verified(&self) -> bool {
        let last = self.last_verified_us.load(Ordering::Relaxed);
        last >= 0 && self.elapsed_us(Instant::now()) - last <= Self::timeout_us()
    }

    pub(crate) fn uncertainty_us(&self) -> Option<u64> {
        self.is_verified()
            .then(|| self.uncertainty_us.load(Ordering::Relaxed) as u64)
    }

    pub(crate) fn check_freshness(&self, now: Instant) -> anyhow::Result<()> {
        let since = self.last_verified_us.load(Ordering::Relaxed).max(0);
        anyhow::ensure!(
            self.elapsed_us(now) - since <= Self::timeout_us(),
            "no recent timing probe verified system clock alignment within ±{MAX_SKEW_US} µs"
        );
        Ok(())
    }

    fn elapsed_us(&self, now: Instant) -> i64 {
        now.saturating_duration_since(self.connected_at)
            .as_micros()
            .try_into()
            .unwrap_or(i64::MAX)
    }

    fn timeout_us() -> i64 {
        PROBE_TIMEOUT.as_micros() as i64
    }

    /// Returns true when playback first becomes eligible. Probe offsets only
    /// qualify the presentation timeline and never become playback corrections.
    pub(crate) fn observe(
        &self,
        sent_us: i64,
        received_us: i64,
        server_minus_sent_us: i64,
        now: Instant,
    ) -> anyhow::Result<bool> {
        self.check_freshness(now)?;
        if !self.advertised.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let Some(rtt) = received_us.checked_sub(sent_us).filter(|rtt| *rtt >= 0) else {
            return Ok(false);
        };
        let upper = server_minus_sent_us;
        let lower = upper.saturating_sub(rtt);

        // The server's receive event is between our send and receive, so
        // asymmetric path delays can put the true offset anywhere in this interval.
        anyhow::ensure!(
            lower <= MAX_SKEW_US && upper >= -MAX_SKEW_US,
            "server system clock is outside the ±{MAX_SKEW_US} µs alignment window"
        );
        if lower < -MAX_SKEW_US || upper > MAX_SKEW_US {
            return Ok(false);
        }

        self.uncertainty_us
            .store(lower.abs().max(upper.abs()), Ordering::Relaxed);
        Ok(self
            .last_verified_us
            .swap(self.elapsed_us(now), Ordering::Relaxed)
            < 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_bridge_requires_a_probe_and_never_reopens_after_expiry() {
        let clock = NativeBridge::new();
        clock.enable();
        assert!(!clock.ready());
        assert!(clock.record_probe(1_000));
        assert!(clock.ready());
        assert_eq!(clock.applied_offset_us(), 1_000);

        let expired = NativeBridge {
            anchor: Instant::now() - Duration::from_secs(10),
            enabled_at_us: AtomicI64::new(0),
            last_probe_us: AtomicI64::new(1),
            ..NativeBridge::new()
        };
        assert!(expired.expired());
        assert!(!expired.record_probe(20_000));
        assert!(!expired.ready());
    }

    #[test]
    fn requires_server_contract_and_rejects_unsupported_versions() {
        let now = Instant::now();
        assert!(SystemPeer::new(now, None)
            .accept_settings(None, None)
            .is_err());
        assert!(SystemPeer::new(now, None)
            .accept_settings(Some(2), None)
            .is_err());
        let peer = SystemPeer::new(now, None);
        peer.accept_settings(Some(1), None).unwrap();
        peer.accept_settings(None, None).unwrap();
        assert!(!peer.is_verified());
        assert!(peer.observe(0, 12_000, 11_000, now).unwrap());
    }

    #[test]
    fn ambiguous_probe_does_not_refresh_a_verified_mapping() {
        let start = Instant::now();
        let peer = SystemPeer::new(start, None);
        peer.accept_settings(Some(1), None).unwrap();
        assert!(peer.observe(0, 2_000, 1_000, start).unwrap());

        let later = start + Duration::from_secs(4);
        assert!(!peer.observe(0, 60_000, 30_000, later).unwrap());
        assert!(peer
            .check_freshness(start + Duration::from_secs(6))
            .is_err());
    }

    #[test]
    fn a_late_probe_cannot_requalify_an_expired_session() {
        let start = Instant::now();
        let peer = SystemPeer::new(start, None);
        peer.accept_settings(Some(1), None).unwrap();
        assert!(peer.observe(0, 2_000, 1_000, start).unwrap());
        let later = start + Duration::from_secs(6);
        assert!(peer.observe(0, 2_000, 1_000, later).is_err());
    }

    #[test]
    fn direct_ptp_requires_the_same_grandmaster_domain_and_timescale() {
        let now = Instant::now();
        let reference = PtpTimeline {
            domain: 7,
            profile: Default::default(),
            transport: Default::default(),
            grandmaster: "020000.fffe.000002".into(),
            gm_time_base: 0,
            utc_offset: Some(37),
        };
        let peer = SystemPeer::new(now, Some(reference.clone()));
        assert!(peer.accept_settings(Some(1), None).is_err());
        peer.accept_settings(Some(1), Some(&reference)).unwrap();
        peer.accept_settings(None, None).unwrap();
        let mut other = reference.clone();
        other.domain = 8;
        assert!(peer.accept_settings(Some(1), Some(&other)).is_err());
        other = reference.clone();
        other.grandmaster = "020000.fffe.000003".into();
        assert!(peer.accept_settings(Some(1), Some(&other)).is_err());
        other = reference.clone();
        other.gm_time_base = 1;
        assert!(peer.accept_settings(Some(1), Some(&other)).is_err());
        other = reference;
        other.utc_offset = None;
        assert!(peer.accept_settings(Some(1), Some(&other)).is_err());
    }

    #[test]
    fn a_provably_misaligned_peer_cannot_schedule_audio() {
        let start = Instant::now();
        let peer = SystemPeer::new(start, None);
        peer.accept_settings(Some(1), None).unwrap();
        assert!(peer.observe(0, 2_000, -30_000, start).is_err());
        assert!(!peer.is_verified());
    }
}
