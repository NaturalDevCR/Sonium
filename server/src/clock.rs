//! Clock selection and coordinated retirement of server playback sessions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use sonium_common::config::{SyncConfig, SyncMode};
use sonium_control::{
    clock_status::{ClockStatus, ReferenceMeasurements, ReferenceState},
    presentation_clock::PresentationEpoch,
    ServerState,
};
use sonium_sync::{
    external_clock::{hardware_timestamping, operator_warning, ExternalClock},
    recovery::ClockRecovery,
    system_clock::{SystemClockError, SYSTEM_CLOCK_POLL},
    time_provider::now_us,
    ClockState, TimeSource,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const CAPABILITY_REFRESH: Duration = Duration::from_secs(5);

struct Provider {
    mode: SyncMode,
    external: Option<ExternalClock>,
}

impl Provider {
    async fn start(config: &SyncConfig, mode: SyncMode) -> anyhow::Result<Self> {
        let external = ExternalClock::start_mode(config, mode).await?;
        if mode == SyncMode::Native && config.mode != SyncMode::Native {
            anyhow::ensure!(
                PresentationEpoch::is_wire_time(now_us()),
                SystemClockError::TimestampOutOfRange
            );
        }
        let provider = Self { mode, external };
        provider.check()?;
        anyhow::ensure!(provider.is_locked(), "clock is not synchronized");
        Ok(provider)
    }

    fn check(&self) -> Result<(), SystemClockError> {
        self.external.as_ref().map_or(Ok(()), ExternalClock::check)
    }

    fn is_locked(&self) -> bool {
        self.external
            .as_ref()
            .is_none_or(|clock| clock.timeline.is_locked())
    }

    fn publish(&self, state: &ServerState, status: &mut ClockStatus) {
        let requested = status.configured_mode;
        let epoch = PresentationEpoch::new(requested, self.mode, self.external.as_ref());
        info!(?requested, effective = ?self.mode, generation = %epoch.id, "Presentation clock activated");
        state.replace_presentation_epoch(Arc::new(epoch));
        status.activate(self.mode, now_us() / 1_000);
    }

    fn refresh_status(&self, status: &mut ClockStatus, hardware: Option<bool>) {
        let mut data = ReferenceMeasurements {
            hardware_timestamping: hardware,
            ..Default::default()
        };
        let Some(clock) = &self.external else {
            status.refresh_reference(ReferenceState::Native, data, None);
            return;
        };
        let snapshot = clock.timeline.snapshot();
        let reference_state = match snapshot.state {
            ClockState::Synchronized => ReferenceState::Synchronized,
            ClockState::Holdover => ReferenceState::Holdover,
            _ => ReferenceState::Unavailable,
        };
        data.uncertainty_us = snapshot.uncertainty_us;
        data.last_sync_age_ms = snapshot
            .last_sync
            .map(|time| time.elapsed().as_millis() as u64);
        if reference_state == ReferenceState::Holdover {
            data.holdover_ms = data.last_sync_age_ms;
        }
        if let Some(discipline) = clock.timeline.discipline() {
            data.frequency_correction_ppm = Some(discipline.frequency_correction_ppm);
            if self.mode == SyncMode::System {
                data.offset_us = Some(discipline.offset_us);
            }
        }
        let ptp = clock.ptp_diagnostics();
        if let (Some(ptp), Some(identity)) = (&ptp, &clock.ptp_identity) {
            data.grandmaster = Some(identity.grandmaster.clone());
            data.offset_us = Some(ptp.master_offset_ns / 1_000);
            data.drift_ppm = ptp.drift_ppm;
            data.path_delay_ns = Some(ptp.path_delay_ns);
            if let Some(index) = ptp.phc_index {
                data.phc_device = Some(format!("/dev/ptp{index}"));
                if data.hardware_timestamping.is_none() {
                    data.hardware_timestamping = Some(true);
                }
            }
        }
        status.refresh_reference(reference_state, data, ptp.and_then(|ptp| ptp.warning));
    }

    fn failure(&self, error: SystemClockError) -> (String, bool) {
        let ptp = self
            .external
            .as_ref()
            .and_then(ExternalClock::ptp_diagnostics);
        let discontinuity = matches!(
            error,
            SystemClockError::Discontinuity | SystemClockError::TimestampOutOfRange
        ) || ptp
            .as_ref()
            .is_some_and(|diagnostics| diagnostics.discontinuity);
        let warning = ptp
            .and_then(|diagnostics| diagnostics.warning)
            .unwrap_or_else(|| error.to_string());
        (warning, discontinuity)
    }
}

pub async fn start(
    config: SyncConfig,
    state: Arc<ServerState>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let mut policy = ClockRecovery::new(&config);
    let mut status = ClockStatus::from_config(&config);
    let hardware = status.interface.as_deref().and_then(hardware_timestamping);
    let mut last_error = None;
    let modes: Vec<_> = config.modes().collect();
    for mode in modes {
        match Provider::start(&config, mode).await {
            Ok(provider) => {
                provider.publish(&state, &mut status);
                provider.refresh_status(&mut status, hardware);
                state.set_clock_status(status.clone());
                if config.mode != SyncMode::Native {
                    tokio::spawn(monitor(
                        config, state, shutdown, policy, provider, status, hardware,
                    ));
                }
                return Ok(());
            }
            Err(error) => {
                warn!(?mode, %error, "Presentation clock unavailable");
                status.fail(mode, operator_warning(&error, mode));
                policy.failed(mode, Instant::now());
                last_error = Some(error);
            }
        }
    }
    Err(last_error.expect("primary mode is always configured"))
}

async fn monitor(
    config: SyncConfig,
    state: Arc<ServerState>,
    shutdown: CancellationToken,
    mut policy: ClockRecovery,
    initial: Provider,
    mut status: ClockStatus,
    mut hardware: Option<bool>,
) {
    let mut capabilities_checked = Instant::now();
    let mut active = Some(initial);
    let mut qualifying: Option<(Provider, Instant)> = None;
    let mut tick = tokio::time::interval(SYSTEM_CLOCK_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => {}
        }
        if capabilities_checked.elapsed() >= CAPABILITY_REFRESH {
            hardware = status.interface.as_deref().and_then(hardware_timestamping);
            capabilities_checked = Instant::now();
        }
        if let Some(provider) = active.as_ref() {
            let health = provider.check().and_then(|()| {
                state
                    .presentation_epoch()
                    .is_usable()
                    .then_some(())
                    .ok_or(SystemClockError::TimestampOutOfRange)
            });
            if let Err(error) = health {
                state.retire_presentation_epoch();
                policy.failed(provider.mode, Instant::now());
                let (warning, discontinuity) = provider.failure(error);
                status.retire(provider.mode, warning, discontinuity);
                warn!(mode = ?provider.mode, %error, "Presentation clock lost; retiring sessions");
                active = None;
            }
        }
        if let Some((candidate, since)) = qualifying.take() {
            match candidate.check() {
                Ok(()) if candidate.is_locked() => {
                    if active.is_none() || since.elapsed() >= policy.stable_for() {
                        candidate.publish(&state, &mut status);
                        active = Some(candidate);
                    } else {
                        qualifying = Some((candidate, since));
                    }
                }
                health => {
                    let (warning, _) =
                        candidate.failure(health.err().unwrap_or(SystemClockError::Stale));
                    status.fail(candidate.mode, warning);
                    policy.failed(candidate.mode, Instant::now());
                }
            }
        }
        status.qualify(qualifying.as_ref().map(|(provider, _)| provider.mode));
        publish_status(&state, &mut status, active.as_ref(), hardware);
        if qualifying.is_some() || (active.is_some() && !config.auto_recover) {
            continue;
        }
        let before = active.as_ref().map(|provider| provider.mode);
        let next = policy.candidates(before, Instant::now()).next();
        if let Some(mode) = next {
            status.qualify(Some(mode));
            publish_status(&state, &mut status, active.as_ref(), hardware);
            let result = tokio::select! {
                _ = shutdown.cancelled() => return,
                result = Provider::start(&config, mode) => result,
            };
            match result {
                Ok(provider) if active.is_none() => {
                    provider.publish(&state, &mut status);
                    active = Some(provider);
                }
                Ok(provider) => {
                    status.candidate_ready(provider.mode);
                    qualifying = Some((provider, Instant::now()));
                }
                Err(error) => {
                    warn!(?mode, %error, "Presentation clock candidate unavailable");
                    status.fail(mode, operator_warning(&error, mode));
                    policy.failed(mode, Instant::now());
                }
            }
            status.qualify(qualifying.as_ref().map(|(provider, _)| provider.mode));
            publish_status(&state, &mut status, active.as_ref(), hardware);
        }
    }
}

fn publish_status(
    state: &ServerState,
    status: &mut ClockStatus,
    active: Option<&Provider>,
    hardware: Option<bool>,
) {
    if let Some(provider) = active {
        provider.refresh_status(status, hardware);
    } else {
        status.refresh_reference(
            ReferenceState::Unavailable,
            ReferenceMeasurements {
                hardware_timestamping: hardware,
                ..Default::default()
            },
            None,
        );
    }
    state.set_clock_status(status.clone());
}
