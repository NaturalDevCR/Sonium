//! Read-only OS discipline monitoring and monotonic Unix presentation time.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{ClockReading, ClockSnapshot, ClockState, PresentationTimestamp, TimeSource};

/// How frequently the server and client monitor the system clock.
pub const SYSTEM_CLOCK_POLL: Duration = Duration::from_millis(250);
const MAX_SAMPLE_AGE: Duration = Duration::from_secs(2);
#[cfg(any(target_os = "linux", test))]
pub(crate) const MAX_PTP_EVIDENCE_AGE: Duration = Duration::from_millis(2_500);
const MAX_CAPTURE_SPAN: Duration = Duration::from_millis(5);
const STEP_THRESHOLD_US: u64 = 50_000;
const MAX_WIRE_UNIX_US: i64 = (i32::MAX as i64 + 1) * 1_000_000 - 1;
const SLEW_PPM: i64 = 500;

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum SystemClockError {
    #[error("system clock health is unknown (no usable OS discipline status)")]
    UnknownHealth,
    #[error("the OS reports that the system clock is unsynchronized")]
    Unsynchronized,
    #[error(
        "system clock uncertainty {measured_us} µs exceeds the configured limit {limit_us} µs"
    )]
    Uncertain { measured_us: u64, limit_us: u64 },
    #[error("the system clock discontinuity requires a fresh playback timeline")]
    Discontinuity,
    #[error("the system clock observation expired or could not be captured reliably")]
    Stale,
    #[error("system wall time is outside the legacy presentation timestamp range")]
    TimestampOutOfRange,
}

/// Phase adjustment and frequency correction reported by the Linux discipline.
#[derive(Clone, Copy)]
pub struct SystemDiscipline {
    pub offset_us: i64,
    pub frequency_correction_ppm: f64,
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    evidence_at: Instant,
    valid_until: Instant,
    unix_us: i64,
    uncertainty_us: u64,
    discipline: Option<SystemDiscipline>,
}

struct Monitor {
    last: Sample,
    holdover_base_us: Option<u64>,
    failure: Option<SystemClockError>,
}

/// An externally disciplined Unix clock for one continuous playback timeline.
/// A caller must poll on a non-audio thread and retire the timeline on error.
pub struct SystemTimeSource {
    origin: Sample,
    correction_us: AtomicI64,
    high_water_us: AtomicI64,
    valid_until_us: AtomicI64,
    max_uncertainty_us: u64,
    monitor: parking_lot::Mutex<Monitor>,
}

impl SystemTimeSource {
    pub fn start(max_uncertainty_us: u64) -> Result<Self, SystemClockError> {
        Self::from_sample(observe_system()?, max_uncertainty_us)
    }

    fn from_sample(sample: Sample, max_uncertainty_us: u64) -> Result<Self, SystemClockError> {
        check_uncertainty(sample.uncertainty_us, max_uncertainty_us)?;
        Ok(Self {
            origin: sample,
            correction_us: AtomicI64::new(0),
            high_water_us: AtomicI64::new(sample.unix_us),
            valid_until_us: AtomicI64::new(micros(sample.valid_until.duration_since(sample.at))),
            max_uncertainty_us,
            monitor: parking_lot::Mutex::new(Monitor {
                last: sample,
                holdover_base_us: None,
                failure: None,
            }),
        })
    }

    pub fn poll(&self) -> Result<(), SystemClockError> {
        self.observe(observe_system())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn start_ptp(
        limit_us: u64,
        ptp_uncertainty_us: u64,
        evidence_at: Instant,
    ) -> Result<Self, SystemClockError> {
        Self::from_sample(observe_with_ptp(ptp_uncertainty_us, evidence_at)?, limit_us)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn poll_ptp(
        &self,
        ptp_uncertainty_us: u64,
        evidence_at: Instant,
    ) -> Result<(), SystemClockError> {
        self.observe(observe_with_ptp(ptp_uncertainty_us, evidence_at))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn check_system_continuity(
        &self,
        ptp_uncertainty_us: u64,
    ) -> Result<(), SystemClockError> {
        self.continuous_ptp_sample(ptp_uncertainty_us).map(|_| ())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn holdover(
        &self,
        maximum: Duration,
        ptp_uncertainty_us: u64,
    ) -> Result<(), SystemClockError> {
        let sample = self.continuous_ptp_sample(ptp_uncertainty_us)?;
        self.holdover_at(sample.at, maximum, sample.uncertainty_us)
    }

    #[cfg(target_os = "linux")]
    fn continuous_ptp_sample(&self, ptp_uncertainty_us: u64) -> Result<Sample, SystemClockError> {
        let mut sample = observe_system()?;
        let monitor = self.monitor.lock();
        self.check_progress(monitor.last, sample)?;
        let projected = self
            .uncorrected_at(sample.at)
            .saturating_add(self.correction_us.load(Ordering::Relaxed));
        sample.uncertainty_us = sample
            .uncertainty_us
            .saturating_add(ptp_uncertainty_us)
            .saturating_add(projected.abs_diff(sample.unix_us));
        check_uncertainty(sample.uncertainty_us, self.max_uncertainty_us)?;
        Ok(sample)
    }

    #[cfg(any(target_os = "linux", test))]
    fn holdover_at(
        &self,
        now: Instant,
        maximum: Duration,
        current_uncertainty_us: u64,
    ) -> Result<(), SystemClockError> {
        let mut monitor = self.monitor.lock();
        // A worker that missed its deadline must not reopen an expired timeline.
        if maximum.is_zero() || !self.usable_at(now) {
            return Err(SystemClockError::Stale);
        }
        // Keep the largest combined error estimate until new Sync evidence.
        let base = monitor
            .last
            .uncertainty_us
            .max(current_uncertainty_us)
            .max(monitor.holdover_base_us.unwrap_or(0));
        let uncertainty_budget = self.max_uncertainty_us.saturating_sub(base);
        // Assume up to 500 ppm relative error until we can measure the clock
        // again. The budget and configured deadline both bound holdover.
        let budget_time = Duration::from_micros(uncertainty_budget.saturating_mul(2_000));
        let expires = monitor.last.evidence_at + maximum.min(budget_time);
        if now >= expires {
            return Err(SystemClockError::Stale);
        }
        self.publish_lease(expires)?;
        monitor.holdover_base_us = Some(base);
        Ok(())
    }

    /// An independently expiring read path for media and audio threads.
    pub fn scheduling_now_if_usable(&self) -> Option<i64> {
        let now = Instant::now();
        self.usable_at(now)
            .then(|| self.scheduling_at(now))
            .filter(|projected| (0..=MAX_WIRE_UNIX_US).contains(projected))
    }

    pub fn is_usable(&self) -> bool {
        self.usable_at(Instant::now())
    }

    fn usable_at(&self, now: Instant) -> bool {
        let Some(elapsed) = now.checked_duration_since(self.origin.at) else {
            return false;
        };
        let elapsed_us = micros(elapsed);
        let mut deadline = self.valid_until_us.load(Ordering::Acquire);
        while deadline >= 0 {
            if elapsed_us <= deadline {
                return true;
            }
            // Once a reader observes expiry, a delayed monitor may not revive
            // these queues. A fresh session must construct a new timeline.
            match self.valid_until_us.compare_exchange(
                deadline,
                -1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return false,
                Err(published) => deadline = published,
            }
        }
        false
    }

    fn publish_lease(&self, until: Instant) -> Result<(), SystemClockError> {
        let deadline = micros(until.duration_since(self.origin.at));
        self.valid_until_us
            .fetch_update(Ordering::Release, Ordering::Relaxed, |old| {
                (old >= 0).then_some(deadline)
            })
            .map(|_| ())
            .map_err(|_| SystemClockError::Stale)
    }

    /// Close this timeline before releasing the queues that consume it.
    pub fn retire(&self) {
        let mut monitor = self.monitor.lock();
        monitor.failure.get_or_insert(SystemClockError::Stale);
        self.valid_until_us.store(-1, Ordering::Release);
    }

    fn observe(
        &self,
        observation: Result<Sample, SystemClockError>,
    ) -> Result<(), SystemClockError> {
        let mut monitor = self.monitor.lock();
        if let Some(error) = monitor.failure {
            return Err(error);
        }
        let result = observation.and_then(|sample| self.adjust(&mut monitor, sample));
        if let Err(error) = result {
            self.valid_until_us.store(-1, Ordering::Release);
            monitor.failure = Some(error);
        }
        result
    }

    fn adjust(&self, monitor: &mut Monitor, mut sample: Sample) -> Result<(), SystemClockError> {
        let elapsed = sample
            .at
            .checked_duration_since(monitor.last.at)
            .ok_or(SystemClockError::Discontinuity)?;
        if !self.usable_at(sample.at)
            || (monitor.holdover_base_us.is_none() && elapsed > MAX_SAMPLE_AGE)
        {
            return Err(SystemClockError::Stale);
        }

        self.check_progress(monitor.last, sample)?;
        let uncorrected = self.uncorrected_at(sample.at);
        let correction = self.correction_us.load(Ordering::Relaxed);
        let error = sample
            .unix_us
            .saturating_sub(uncorrected.saturating_add(correction));
        let elapsed_us = micros(elapsed);

        let max_adjustment = elapsed_us * SLEW_PPM / 1_000_000;
        let adjustment = error.clamp(-max_adjustment, max_adjustment);
        sample.uncertainty_us = sample
            .uncertainty_us
            .saturating_add(error.abs_diff(adjustment));
        check_uncertainty(sample.uncertainty_us, self.max_uncertainty_us)?;

        self.publish_lease(sample.valid_until)?;
        self.correction_us
            .store(correction.saturating_add(adjustment), Ordering::Relaxed);
        monitor.last = sample;
        monitor.holdover_base_us = None;
        Ok(())
    }

    fn check_progress(&self, previous: Sample, sample: Sample) -> Result<(), SystemClockError> {
        let elapsed = sample
            .at
            .checked_duration_since(previous.at)
            .ok_or(SystemClockError::Discontinuity)?;
        let correction = self.correction_us.load(Ordering::Relaxed);
        let projected = self.uncorrected_at(sample.at).saturating_add(correction);
        let wall_progress = sample.unix_us.saturating_sub(previous.unix_us);
        if wall_progress.abs_diff(micros(elapsed)) > STEP_THRESHOLD_US
            || sample.unix_us.abs_diff(projected) > STEP_THRESHOLD_US
        {
            return Err(SystemClockError::Discontinuity);
        }
        Ok(())
    }

    fn uncorrected_at(&self, now: Instant) -> i64 {
        self.origin
            .unix_us
            .saturating_add(micros(now.saturating_duration_since(self.origin.at)))
    }

    fn scheduling_at(&self, now: Instant) -> i64 {
        let projected = self
            .uncorrected_at(now)
            .saturating_add(self.correction_us.load(Ordering::Relaxed));
        // A negative correction may briefly pause the projection. Readers can
        // never see a value below the high-water mark for this timeline.
        self.high_water_us
            .fetch_max(projected, Ordering::Relaxed)
            .max(projected)
    }

    pub fn discipline(&self) -> Option<SystemDiscipline> {
        self.monitor.lock().last.discipline
    }

    fn snapshot_at(&self, now: Instant) -> ClockSnapshot {
        let monitor = self.monitor.lock();
        let elapsed = now.saturating_duration_since(monitor.last.evidence_at);
        let state = match monitor.failure {
            Some(SystemClockError::UnknownHealth) => ClockState::Unknown,
            Some(SystemClockError::Discontinuity | SystemClockError::TimestampOutOfRange) => {
                ClockState::Discontinuous
            }
            Some(_) => ClockState::Stale,
            None if !self.usable_at(now) => ClockState::Stale,
            None if monitor.holdover_base_us.is_some() => ClockState::Holdover,
            None => ClockState::Synchronized,
        };
        let uncertainty_us = match monitor.failure {
            Some(SystemClockError::Uncertain { measured_us, .. }) => Some(measured_us),
            None if state == ClockState::Synchronized => Some(monitor.last.uncertainty_us),
            None if state == ClockState::Holdover => monitor
                .holdover_base_us
                .map(|base| base.saturating_add((micros(elapsed) as u64).div_ceil(2_000))),
            _ => None,
        };
        ClockSnapshot {
            state,
            uncertainty_us,
            last_sync: Some(monitor.last.evidence_at),
            ..Default::default()
        }
    }
}

impl TimeSource for SystemTimeSource {
    fn reference_now(&self) -> Option<ClockReading> {
        if !self.is_locked() {
            return None;
        }
        wall_capture()
            .ok()
            .map(|(reference, monotonic, _)| ClockReading {
                reference: PresentationTimestamp::from_unix_micros(reference),
                monotonic,
            })
    }

    fn now_server_us(&self) -> i64 {
        self.scheduling_at(Instant::now())
    }

    fn snapshot(&self) -> ClockSnapshot {
        self.snapshot_at(Instant::now())
    }

    fn is_locked(&self) -> bool {
        self.snapshot().state == ClockState::Synchronized
    }

    fn name(&self) -> &'static str {
        "system"
    }
}

fn check_uncertainty(measured_us: u64, limit_us: u64) -> Result<(), SystemClockError> {
    if measured_us > limit_us {
        return Err(SystemClockError::Uncertain {
            measured_us,
            limit_us,
        });
    }
    Ok(())
}

fn micros(duration: Duration) -> i64 {
    duration.as_micros().try_into().unwrap_or(i64::MAX)
}

fn wall_capture() -> Result<(i64, Instant, u64), SystemClockError> {
    let before = Instant::now();
    let wall = SystemTime::now();
    let span = Instant::now()
        .checked_duration_since(before)
        .filter(|span| *span <= MAX_CAPTURE_SPAN)
        .ok_or(SystemClockError::Stale)?;
    let unix = wall
        .duration_since(UNIX_EPOCH)
        .ok()
        .filter(|unix| unix.as_secs() <= i32::MAX as u64)
        .ok_or(SystemClockError::TimestampOutOfRange)?;
    Ok((micros(unix), before + span / 2, micros(span) as u64))
}

fn observe_system() -> Result<Sample, SystemClockError> {
    let (max_error_us, discipline) = os_discipline()?;
    let (unix_us, at, capture_span_us) = wall_capture()?;
    Ok(Sample {
        at,
        evidence_at: at,
        valid_until: at + MAX_SAMPLE_AGE,
        unix_us,
        uncertainty_us: max_error_us.saturating_add(capture_span_us),
        discipline: Some(discipline),
    })
}

#[cfg(target_os = "linux")]
fn observe_with_ptp(
    ptp_uncertainty_us: u64,
    evidence_at: Instant,
) -> Result<Sample, SystemClockError> {
    let mut sample = observe_system()?;
    sample.evidence_at = evidence_at;
    sample.valid_until = sample.valid_until.min(evidence_at + MAX_PTP_EVIDENCE_AGE);
    if sample.at >= sample.valid_until {
        return Err(SystemClockError::Stale);
    }
    sample.uncertainty_us = sample.uncertainty_us.saturating_add(ptp_uncertainty_us);
    Ok(sample)
}

#[cfg(target_os = "linux")]
fn os_discipline() -> Result<(u64, SystemDiscipline), SystemClockError> {
    // SAFETY: timex is an integer C struct. Its zeroed modes field makes this
    // a read-only query, and adjtimex may write the owned struct during the call.
    let mut status: libc::timex = unsafe { std::mem::zeroed() };
    let state = unsafe { libc::adjtimex(&mut status) };
    if state < 0 {
        return Err(SystemClockError::UnknownHealth);
    }
    if state == libc::TIME_ERROR || status.status & (libc::STA_UNSYNC | libc::STA_CLOCKERR) != 0 {
        return Err(SystemClockError::Unsynchronized);
    }
    let max_error_us =
        u64::try_from(status.maxerror).map_err(|_| SystemClockError::UnknownHealth)?;
    let offset_us = if status.status & libc::STA_NANO == 0 {
        status.offset
    } else {
        status.offset / 1_000
    };
    Ok((
        max_error_us,
        SystemDiscipline {
            offset_us: offset_us as i64,
            frequency_correction_ppm: status.freq as f64 / 65_536.0,
        },
    ))
}

#[cfg(not(target_os = "linux"))]
fn os_discipline() -> Result<(u64, SystemDiscipline), SystemClockError> {
    Err(SystemClockError::UnknownHealth)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIX_US: i64 = 1_700_000_000_000_000;

    fn sample(at: Instant, unix_us: i64, uncertainty_us: u64) -> Sample {
        Sample {
            at,
            evidence_at: at,
            valid_until: at + MAX_SAMPLE_AGE,
            unix_us,
            uncertainty_us,
            discipline: None,
        }
    }

    #[test]
    fn projection_slews_toward_wall_clock_at_a_bounded_rate() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        let first = start + Duration::from_secs(1);
        clock
            .observe(Ok(sample(first, UNIX_US + 1_001_000, 2_000)))
            .unwrap();
        assert_eq!(clock.scheduling_at(first), UNIX_US + 1_000_500);

        let second = first + Duration::from_secs(1);
        let before = clock.scheduling_at(second);
        clock
            .observe(Ok(sample(second, UNIX_US + 2_000_100, 2_000)))
            .unwrap();
        assert_eq!(clock.scheduling_at(second), before);
        assert_eq!(
            clock.scheduling_at(second + Duration::from_millis(1)),
            UNIX_US + 2_001_100
        );
    }

    #[test]
    fn wall_steps_in_either_direction_latch_without_changing_the_timeline() {
        for step in [200_000, -200_000] {
            let start = Instant::now();
            let clock =
                SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
            let next = start + Duration::from_secs(1);
            assert!(matches!(
                clock.observe(Ok(sample(next, UNIX_US + 1_000_000 + step, 2_000))),
                Err(SystemClockError::Discontinuity)
            ));
            assert_eq!(clock.scheduling_at(next), UNIX_US + 1_000_000);
            assert!(!clock.usable_at(next));
            let later = next + Duration::from_secs(1);
            assert!(clock
                .observe(Ok(sample(later, UNIX_US + 2_000_000, 2_000)))
                .is_err());
            assert_eq!(clock.snapshot_at(later).state, ClockState::Discontinuous);
        }
    }

    #[test]
    fn excessive_uncertainty_and_missing_health_are_never_synchronized() {
        let start = Instant::now();
        assert!(matches!(
            SystemTimeSource::from_sample(sample(start, UNIX_US, 5_001), 5_000),
            Err(SystemClockError::Uncertain { .. })
        ));

        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        assert_eq!(clock.snapshot_at(start).uncertainty_us, Some(2_000));
        assert_eq!(
            clock.snapshot_at(start + Duration::from_secs(3)).state,
            ClockState::Stale
        );
        assert!(clock.observe(Err(SystemClockError::UnknownHealth)).is_err());
        assert_eq!(clock.snapshot_at(start).state, ClockState::Unknown);
    }

    #[test]
    fn scheduling_stops_at_expiry_even_without_a_poll() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        assert!(clock.usable_at(start + Duration::from_secs(1)));
        assert!(!clock.usable_at(start + Duration::from_secs(3)));
        clock.retire();
        assert!(!clock.usable_at(start + Duration::from_secs(1)));
    }

    #[test]
    fn holdover_grows_uncertainty_and_expires_at_the_budget() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 3_000).unwrap();
        let after_loss = start + Duration::from_secs(1);
        clock
            .holdover_at(after_loss, Duration::from_secs(3), 0)
            .unwrap();
        let report = clock.snapshot_at(after_loss);
        assert_eq!(report.state, ClockState::Holdover);
        assert_eq!(report.uncertainty_us, Some(2_500));
        assert_eq!(clock.scheduling_at(after_loss), UNIX_US + 1_000_000);

        let expired = start + Duration::from_millis(2_001);
        assert!(!clock.usable_at(expired));
        assert_eq!(clock.snapshot_at(expired).state, ClockState::Stale);
        assert!(clock
            .observe(Ok(sample(expired, UNIX_US + 2_001_000, 2_000)))
            .is_err());
    }

    #[test]
    fn a_fresh_sample_can_recover_before_the_holdover_deadline() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        clock
            .holdover_at(start + Duration::from_secs(1), Duration::from_secs(3), 0)
            .unwrap();
        let fresh = start + Duration::from_millis(2_100);
        assert!(clock.usable_at(fresh));
        clock
            .observe(Ok(sample(fresh, UNIX_US + 2_100_000, 2_000)))
            .unwrap();
        assert_eq!(clock.snapshot_at(fresh).state, ClockState::Synchronized);
    }

    #[test]
    fn holdover_horizon_uses_sync_ingress_instead_of_the_query_time() {
        let received = Instant::now();
        let capture = received + Duration::from_secs(1);
        let mut observation = sample(capture, UNIX_US, 1_000);
        observation.evidence_at = received;
        let clock = SystemTimeSource::from_sample(observation, 10_000).unwrap();
        clock
            .holdover_at(capture, Duration::from_secs(3), 0)
            .unwrap();
        assert_eq!(clock.snapshot_at(capture).last_sync, Some(received));
        assert_eq!(clock.snapshot_at(capture).uncertainty_us, Some(1_500));

        let after_expiry = received + Duration::from_millis(3_001);
        assert!(!clock.usable_at(after_expiry));
        assert!(clock
            .publish_lease(after_expiry + Duration::from_secs(1))
            .is_err());
    }

    #[test]
    fn a_worse_phc_alignment_shortens_holdover_and_raises_reported_uncertainty() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        let later = start + Duration::from_secs(1);
        clock
            .holdover_at(later, Duration::from_secs(5), 4_000)
            .unwrap();
        assert_eq!(clock.snapshot_at(later).uncertainty_us, Some(4_500));
        clock
            .holdover_at(later, Duration::from_secs(5), 3_000)
            .unwrap();
        assert_eq!(clock.snapshot_at(later).uncertainty_us, Some(4_500));
        assert!(!clock.usable_at(start + Duration::from_millis(2_001)));
    }

    #[test]
    fn a_long_monitoring_gap_requires_a_new_timeline() {
        let start = Instant::now();
        let clock = SystemTimeSource::from_sample(sample(start, UNIX_US, 2_000), 5_000).unwrap();
        let later = start + Duration::from_secs(3);
        assert!(matches!(
            clock.observe(Ok(sample(later, UNIX_US + 3_000_000, 2_000))),
            Err(SystemClockError::Stale)
        ));
    }
}
