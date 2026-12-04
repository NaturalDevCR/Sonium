//! Bounded diagnostics published by the server clock supervisor.

use std::collections::VecDeque;

use serde::Serialize;
use sonium_common::config::{SyncConfig, SyncMode};

const MAX_FALLBACK_HISTORY: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceState {
    Native,
    Synchronized,
    Holdover,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    Normal,
    Fallback,
    Qualifying,
    Waiting,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Available,
    Unavailable,
    Unsupported,
    Unchecked,
}

#[derive(Clone, Debug, Serialize)]
pub struct ClockProvider {
    pub mode: SyncMode,
    pub authorized: bool,
    pub status: ProviderStatus,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ClockFallback {
    pub at_ms: i64,
    pub from: SyncMode,
    pub to: SyncMode,
}

/// Latest health for the active reference. Unknown measurements remain absent.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ReferenceMeasurements {
    pub phc_device: Option<String>,
    pub grandmaster: Option<String>,
    pub hardware_timestamping: Option<bool>,
    pub offset_us: Option<i64>,
    pub uncertainty_us: Option<u64>,
    pub drift_ppm: Option<f64>,
    pub frequency_correction_ppm: Option<f64>,
    pub last_sync_age_ms: Option<u64>,
    pub holdover_ms: Option<u64>,
    pub path_delay_ns: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ClockStatus {
    pub configured_mode: SyncMode,
    pub effective_mode: Option<SyncMode>,
    pub state: ReferenceState,
    pub recovery: RecoveryState,
    pub recovering_mode: Option<SyncMode>,
    pub providers: Vec<ClockProvider>,
    pub interface: Option<String>,
    pub configured_phc: Option<String>,
    pub ptp_domain: Option<u8>,
    #[serde(flatten)]
    pub measurements: ReferenceMeasurements,
    pub warning: Option<String>,
    pub fallback_history: VecDeque<ClockFallback>,
    pub fallback_total: u64,
    pub discontinuities_total: u64,
    #[serde(skip)]
    order: Vec<SyncMode>,
    #[serde(skip)]
    last_effective: Option<SyncMode>,
}

impl Default for ClockStatus {
    fn default() -> Self {
        let mut status = Self::from_config(&SyncConfig::default());
        status.activate(SyncMode::Native, 0);
        status
    }
}

impl ClockStatus {
    pub fn from_config(config: &SyncConfig) -> Self {
        let order: Vec<_> = config.modes().collect();
        let providers = [
            SyncMode::Native,
            SyncMode::System,
            SyncMode::PtpSoftware,
            SyncMode::PtpHardware,
        ]
        .into_iter()
        .map(|mode| {
            let (status, warning) = if mode == SyncMode::Native {
                (ProviderStatus::Available, None)
            } else if !cfg!(target_os = "linux") {
                (
                    ProviderStatus::Unsupported,
                    Some("This provider currently requires Linux.".into()),
                )
            } else {
                (ProviderStatus::Unchecked, None)
            };
            ClockProvider {
                mode,
                authorized: order.contains(&mode),
                status,
                warning,
            }
        })
        .collect();
        Self {
            configured_mode: config.mode,
            effective_mode: None,
            state: ReferenceState::Unavailable,
            recovery: RecoveryState::Waiting,
            recovering_mode: None,
            providers,
            interface: config.ptp.as_ref().map(|ptp| ptp.interface.clone()),
            configured_phc: config
                .ptp
                .as_ref()
                .filter(|_| order.contains(&SyncMode::PtpHardware))
                .map(|ptp| ptp.clock_device.clone()),
            ptp_domain: config.ptp.as_ref().map(|ptp| ptp.domain),
            measurements: ReferenceMeasurements::default(),
            warning: None,
            fallback_history: VecDeque::new(),
            fallback_total: 0,
            discontinuities_total: 0,
            order,
            last_effective: None,
        }
    }

    pub fn activate(&mut self, mode: SyncMode, at_ms: i64) {
        let from = self.last_effective.unwrap_or(self.configured_mode);
        if self.rank(mode) > self.rank(from) {
            self.fallback_total = self.fallback_total.saturating_add(1);
            if self.fallback_history.len() == MAX_FALLBACK_HISTORY {
                self.fallback_history.pop_front();
            }
            self.fallback_history.push_back(ClockFallback {
                at_ms,
                from,
                to: mode,
            });
        }
        self.effective_mode = Some(mode);
        self.last_effective = Some(mode);
        self.recovering_mode = None;
        self.state = if mode == SyncMode::Native {
            ReferenceState::Native
        } else {
            ReferenceState::Synchronized
        };
        self.measurements = ReferenceMeasurements::default();
        self.set_provider(mode, ProviderStatus::Available, None);
        self.refresh_recovery();
    }

    pub fn candidate_ready(&mut self, mode: SyncMode) {
        self.set_provider(mode, ProviderStatus::Available, None);
    }

    pub fn fail(&mut self, mode: SyncMode, warning: String) {
        self.set_provider(mode, ProviderStatus::Unavailable, Some(warning));
    }

    pub fn retire(&mut self, mode: SyncMode, warning: String, discontinuity: bool) {
        self.fail(mode, warning);
        if discontinuity {
            self.discontinuities_total = self.discontinuities_total.saturating_add(1);
        }
        self.effective_mode = None;
        self.state = ReferenceState::Unavailable;
        self.measurements = ReferenceMeasurements::default();
        self.refresh_recovery();
    }

    pub fn qualify(&mut self, mode: Option<SyncMode>) {
        self.recovering_mode = mode;
        self.refresh_recovery();
    }

    pub fn refresh_reference(
        &mut self,
        state: ReferenceState,
        measurements: ReferenceMeasurements,
        warning: Option<String>,
    ) {
        self.state = state;
        self.measurements = measurements;
        self.warning = warning.or_else(|| {
            let mode = self
                .last_effective
                .filter(|_| self.effective_mode.is_none())
                .unwrap_or(self.configured_mode);
            self.providers
                .iter()
                .find(|provider| provider.mode == mode)?
                .warning
                .clone()
        });
    }

    fn rank(&self, mode: SyncMode) -> usize {
        self.order
            .iter()
            .position(|candidate| *candidate == mode)
            .unwrap_or(usize::MAX)
    }

    fn refresh_recovery(&mut self) {
        self.recovery = match (self.effective_mode, self.recovering_mode) {
            (None, _) => RecoveryState::Waiting,
            (Some(_), Some(_)) => RecoveryState::Qualifying,
            (Some(mode), None) if mode != self.configured_mode => RecoveryState::Fallback,
            _ => RecoveryState::Normal,
        };
    }

    fn set_provider(&mut self, mode: SyncMode, status: ProviderStatus, warning: Option<String>) {
        if let Some(provider) = self
            .providers
            .iter_mut()
            .find(|provider| provider.mode == mode)
        {
            if provider.status != ProviderStatus::Unsupported {
                provider.status = status;
            }
            provider.warning = warning;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_bounded_fallbacks_and_clears_retired_measurements() {
        let mut status = ClockStatus::from_config(&SyncConfig {
            mode: SyncMode::PtpHardware,
            fallback: vec![SyncMode::System, SyncMode::Native],
            ..SyncConfig::default()
        });
        for at_ms in 0..18 {
            status.activate(SyncMode::PtpHardware, at_ms);
            status.refresh_reference(
                ReferenceState::Holdover,
                ReferenceMeasurements {
                    uncertainty_us: Some(300),
                    ..ReferenceMeasurements::default()
                },
                None,
            );
            status.retire(SyncMode::PtpHardware, "Clock changed".into(), true);
            assert_eq!(status.state, ReferenceState::Unavailable);
            assert_eq!(status.measurements.uncertainty_us, None);
            status.activate(SyncMode::System, at_ms);
            assert_eq!(status.recovery, RecoveryState::Fallback);
            status.qualify(Some(SyncMode::PtpHardware));
            assert_eq!(status.recovery, RecoveryState::Qualifying);
        }
        assert_eq!(status.fallback_total, 18);
        assert_eq!(status.discontinuities_total, 18);
        assert_eq!(status.fallback_history.len(), 16);
        assert_eq!(status.fallback_history.front().unwrap().at_ms, 2);
    }
}
