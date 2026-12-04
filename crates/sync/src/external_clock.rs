//! Owns the monitoring lifetime of an explicitly selected external clock.
use std::sync::Arc;

use sonium_common::config::{SyncConfig, SyncMode};
use sonium_protocol::messages::PtpTimeline;

use crate::system_clock::{SystemClockError, SystemTimeSource};
use crate::TimeSource;

#[derive(Clone)]
pub struct PtpDiagnostics {
    pub master_offset_ns: i64,
    pub path_delay_ns: u64,
    pub phc_index: Option<u32>,
    /// Observed change in master offset over a multi-second window.
    pub drift_ppm: Option<f64>,
    pub warning: Option<String>,
    pub discontinuity: bool,
}

#[cfg(target_os = "linux")]
impl PtpDiagnostics {
    pub(crate) fn from_health(health: &crate::ptp::PtpHealth) -> Self {
        Self {
            master_offset_ns: health.master_offset_ns,
            path_delay_ns: health.path_delay_ns,
            phc_index: health.phc_index,
            drift_ppm: None,
            warning: None,
            discontinuity: false,
        }
    }
}

/// Read-only NIC capability query. An unavailable OS or interface is unknown.
pub fn hardware_timestamping(interface: &str) -> Option<bool> {
    #[cfg(target_os = "linux")]
    return crate::phc::linux::hardware_timestamping(interface);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = interface;
        None
    }
}

/// Summarize clock startup errors without exposing daemon socket paths.
pub fn operator_warning(error: &anyhow::Error, mode: SyncMode) -> String {
    if let Some(error) = error.downcast_ref::<SystemClockError>() {
        return error.to_string();
    }
    #[cfg(target_os = "linux")]
    if let Some(error) = error.downcast_ref::<crate::ptp::PtpError>() {
        return error.operator_warning();
    }
    if !cfg!(target_os = "linux") && mode.is_ptp() {
        "PTP requires LinuxPTP on Linux.".into()
    } else {
        "Clock provider could not be started. Check the Sonium logs.".into()
    }
}

pub struct ExternalClock {
    pub timeline: Arc<SystemTimeSource>,
    pub ptp_identity: Option<PtpTimeline>,
    ptp_diagnostics: Option<Arc<parking_lot::RwLock<PtpDiagnostics>>>,
    #[cfg(target_os = "linux")]
    worker: Option<tokio::task::JoinHandle<()>>,
}

impl ExternalClock {
    pub async fn start_mode(config: &SyncConfig, mode: SyncMode) -> anyhow::Result<Option<Self>> {
        anyhow::ensure!(
            config.modes().any(|authorized| authorized == mode),
            "clock mode {mode:?} is not authorized"
        );
        let limit = u64::from(config.max_uncertainty_ms) * 1_000;
        let clock = match mode {
            SyncMode::Native => return Ok(None),
            SyncMode::System => Self {
                timeline: Arc::new(SystemTimeSource::start(limit)?),
                ptp_identity: None,
                ptp_diagnostics: None,
                #[cfg(target_os = "linux")]
                worker: None,
            },
            SyncMode::PtpSoftware | SyncMode::PtpHardware => {
                #[cfg(target_os = "linux")]
                {
                    Self::start_ptp(
                        config.ptp.as_ref().expect("validated PTP config").clone(),
                        mode,
                        limit,
                    )
                    .await?
                }
                #[cfg(not(target_os = "linux"))]
                match mode {
                    SyncMode::PtpHardware => {
                        anyhow::bail!("ptp_hardware requires LinuxPTP on Linux")
                    }
                    _ => anyhow::bail!("ptp_software requires LinuxPTP on Linux"),
                }
            }
        };

        tracing::debug!(
            ?mode,
            uncertainty_us = ?clock.timeline.snapshot().uncertainty_us,
            "External clock candidate qualified"
        );
        Ok(Some(clock))
    }

    pub fn ptp_diagnostics(&self) -> Option<PtpDiagnostics> {
        self.ptp_diagnostics
            .as_ref()
            .map(|health| health.read().clone())
    }

    pub fn check(&self) -> Result<(), SystemClockError> {
        if self.ptp_identity.is_some() {
            // The separate worker owns the potentially slow daemon queries.
            return self
                .timeline
                .is_usable()
                .then_some(())
                .ok_or(SystemClockError::Stale);
        }
        self.timeline.poll()
    }

    #[cfg(target_os = "linux")]
    async fn start_ptp(
        config: sonium_common::config::PtpConfig,
        mode: SyncMode,
        limit_us: u64,
    ) -> anyhow::Result<Self> {
        let mut probe = crate::ptp::linux::Pmc::new(config, mode, limit_us)?;
        let (initial, evidence_at) = probe.query().await?;
        let identity = initial.timeline.clone();
        let clock = Arc::new(SystemTimeSource::start_ptp(
            limit_us,
            initial.uncertainty_us(),
            evidence_at,
        )?);
        let diagnostics = Arc::new(parking_lot::RwLock::new(PtpDiagnostics::from_health(
            &initial,
        )));
        let worker =
            tokio::spawn(probe.monitor(clock.clone(), initial, evidence_at, diagnostics.clone()));
        Ok(Self {
            timeline: clock,
            ptp_identity: Some(identity),
            ptp_diagnostics: Some(diagnostics),
            worker: Some(worker),
        })
    }
}

impl Drop for ExternalClock {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(worker) = &self.worker {
            worker.abort();
        }
        self.timeline.retire();
    }
}
