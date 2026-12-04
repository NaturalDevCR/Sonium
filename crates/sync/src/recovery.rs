//! Ordered, operator-authorized clock selection with a retry cooldown.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use sonium_common::config::{SyncConfig, SyncMode};

pub struct ClockRecovery {
    modes: Vec<SyncMode>,
    retry_at: HashMap<SyncMode, Instant>,
    stable_for: Duration,
}

impl ClockRecovery {
    pub fn new(config: &SyncConfig) -> Self {
        Self {
            modes: config.modes().collect(),
            retry_at: HashMap::new(),
            stable_for: Duration::from_millis(u64::from(config.recovery_stable_ms)),
        }
    }

    pub fn failed(&mut self, mode: SyncMode, now: Instant) {
        self.retry_at.insert(mode, now + self.stable_for);
    }

    pub fn candidates(
        &self,
        before: Option<SyncMode>,
        now: Instant,
    ) -> impl Iterator<Item = SyncMode> + '_ {
        self.modes
            .iter()
            .copied()
            .take_while(move |mode| before != Some(*mode))
            .filter(move |mode| !self.retry_at.get(mode).is_some_and(|retry| now < *retry))
    }

    pub fn stable_for(&self) -> Duration {
        self.stable_for
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_reference_does_not_preempt_fallback_until_its_cooldown() {
        let start = Instant::now();
        let mut policy = ClockRecovery::new(&SyncConfig {
            mode: SyncMode::PtpHardware,
            fallback: vec![SyncMode::System, SyncMode::Native],
            recovery_stable_ms: 2_000,
            ..SyncConfig::default()
        });
        policy.failed(SyncMode::PtpHardware, start);
        assert_eq!(
            policy.candidates(None, start).next(),
            Some(SyncMode::System)
        );
        assert_eq!(
            policy.candidates(Some(SyncMode::System), start).next(),
            None
        );
        assert_eq!(
            policy
                .candidates(Some(SyncMode::System), start + Duration::from_secs(2))
                .next(),
            Some(SyncMode::PtpHardware)
        );
    }
}
