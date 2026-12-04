//! LinuxPTP software timestamping evidence from the local management socket.

use std::collections::HashMap;
use std::time::Duration;

use crate::system_clock::MAX_PTP_EVIDENCE_AGE;

use sonium_common::config::{PtpConfig, PtpProfile, PtpTransport};
use sonium_protocol::messages::PtpTimeline;

const MAX_INGRESS_AGE_NS: i64 = MAX_PTP_EVIDENCE_AGE.as_nanos() as i64;
const MAX_FUTURE_INGRESS_NS: i64 = 5_000_000;

#[derive(Debug, thiserror::Error)]
pub(crate) enum PtpError {
    #[error("LinuxPTP health unavailable: {0}")]
    Unavailable(String),
    #[error("incompatible LinuxPTP clock: {0}")]
    Incompatible(&'static str),
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Discontinuous(&'static str),
    #[cfg(target_os = "linux")]
    #[error("hardware PTP unavailable: {0}")]
    Hardware(String),
}

#[cfg(target_os = "linux")]
impl PtpError {
    pub fn operator_warning(&self) -> String {
        match self {
            Self::Unavailable(_) => "LinuxPTP evidence is unavailable. Check ptp4l, the configured interface, and management socket access.".into(),
            Self::Incompatible(reason) => format!("Incompatible PTP reference: {reason}."),
            Self::Discontinuous(reason) => (*reason).into(),
            Self::Hardware(_) => "Hardware PTP qualification failed. Check NIC timestamping, PHC access, and phc2sys.".into(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum IngressClock {
    Realtime(i64),
    Phc { index: u32, now_ns: i64 },
}

impl IngressClock {
    fn phc_index(self) -> Option<u32> {
        match self {
            Self::Realtime(_) => None,
            Self::Phc { index, .. } => Some(index),
        }
    }

    fn now_ns(self) -> i64 {
        match self {
            Self::Realtime(now_ns) | Self::Phc { now_ns, .. } => now_ns,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PtpHealth {
    pub timeline: PtpTimeline,
    pub master_offset_ns: i64,
    pub path_delay_ns: u64,
    pub phc_index: Option<u32>,
    pub phc_to_system_us: Option<u64>,
    pub ingress_ns: i64,
    pub ingress_age: Duration,
}

impl PtpHealth {
    // With nonnegative one-way delays, half the RTT bounds the contribution
    // of unknown path asymmetry. Add the measured residual conservatively.
    pub fn uncertainty_us(&self) -> u64 {
        self.master_offset_ns
            .unsigned_abs()
            .saturating_add(self.path_delay_ns)
            .div_ceil(1_000)
            .saturating_add(self.phc_to_system_us.unwrap_or(0))
    }

    pub fn same_reference(&self, other: &Self) -> bool {
        self.timeline == other.timeline
    }
}

struct Response<'a> {
    clock_id: &'a str,
    port: u16,
    fields: HashMap<&'a str, &'a str>,
}

impl<'a> Response<'a> {
    fn field(&self, name: &'static str) -> Result<&'a str, PtpError> {
        self.fields
            .get(name)
            .copied()
            .ok_or_else(|| PtpError::Unavailable(format!("missing {name} in pmc response")))
    }

    fn number<T: std::str::FromStr>(&self, name: &'static str) -> Result<T, PtpError> {
        self.field(name)?
            .parse()
            .map_err(|_| PtpError::Incompatible("invalid numeric management reply"))
    }
}

fn responses(output: &str) -> Result<HashMap<&str, Response<'_>>, PtpError> {
    let mut sets = HashMap::new();
    let mut current = None;
    for line in output.lines() {
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else { continue };
        let Some(second) = words.next() else { continue };
        if second == "seq" {
            current = None;
            let Some((clock_id, port)) = first.rsplit_once('-') else {
                continue;
            };
            let Ok(port) = port.parse() else { continue };
            if let (Some(_), Some("RESPONSE"), Some("MANAGEMENT"), Some(name)) =
                (words.next(), words.next(), words.next(), words.next())
            {
                if sets
                    .insert(
                        name,
                        Response {
                            clock_id,
                            port,
                            fields: HashMap::new(),
                        },
                    )
                    .is_some()
                {
                    return Err(PtpError::Incompatible(
                        "multiple replies for one dataset (expected one follower port)",
                    ));
                }
                current = Some(name);
            }
        } else if line.starts_with(char::is_whitespace) {
            if let Some(response) = current.and_then(|name| sets.get_mut(name)) {
                if response.fields.insert(first, second).is_some() {
                    return Err(PtpError::Incompatible("duplicate management field"));
                }
            }
        }
    }
    Ok(sets)
}

fn valid_clock_id(id: &str) -> bool {
    let mut parts = id.split('.');
    [6, 4, 6].into_iter().all(|size| {
        parts
            .next()
            .is_some_and(|part| part.len() == size && part.bytes().all(|b| b.is_ascii_hexdigit()))
    }) && parts.next().is_none()
        && id != "000000.0000.000000"
        && !id.eq_ignore_ascii_case("ffffff.ffff.ffffff")
}

pub(crate) fn parse_report(
    output: &str,
    config: &PtpConfig,
    clock: IngressClock,
) -> Result<PtpHealth, PtpError> {
    let sets = responses(output)?;
    let get = |name: &str| {
        sets.get(name).ok_or_else(|| {
            PtpError::Unavailable(format!("no {name} reply from the management socket"))
        })
    };
    let defaults = get("DEFAULT_DATA_SET")?;
    let port = sets.get("PORT_PROPERTIES_NP").ok_or_else(|| {
        PtpError::Unavailable(
            "PORT_PROPERTIES_NP did not reply; check access to the ptp4l local read/write socket"
                .into(),
        )
    })?;
    let desc = get("CLOCK_DESCRIPTION")?;
    let status = get("TIME_STATUS_NP")?;
    let time = get("TIME_PROPERTIES_DATA_SET")?;
    if !valid_clock_id(defaults.clock_id)
        || [port, desc, status, time]
            .iter()
            .any(|set| set.clock_id != defaults.clock_id)
        || port.port == 0
        || port.port != desc.port
        || defaults.number::<u16>("numberPorts")? != 1
        || defaults.number::<u8>("domainNumber")? != config.domain
        || port.field("interface")? != config.interface
    {
        return Err(PtpError::Incompatible(
            "expected one matching PTP port and domain",
        ));
    }
    let timestamping = port.field("timestamping")?;
    if let Some(index) = clock.phc_index() {
        if !matches!(timestamping, "HARDWARE" | "ONESTEP" | "P2P1STEP") {
            return Err(PtpError::Incompatible(
                "the daemon port is not using hardware timestamps",
            ));
        }
        let hwclock = sets.get("PORT_HWCLOCK_NP").ok_or(PtpError::Incompatible(
            "LinuxPTP must report the port's PHC using PORT_HWCLOCK_NP",
        ))?;
        if hwclock.port != port.port
            || hwclock.clock_id != port.clock_id
            || hwclock.number::<u32>("phcIndex")? != index
            || hwclock.number::<u8>("flags")? != 0
        {
            return Err(PtpError::Incompatible(
                "LinuxPTP PHC does not match the selected NIC's physical clock",
            ));
        }
    } else if timestamping != "SOFTWARE" {
        return Err(PtpError::Incompatible(
            "the daemon port is not using software timestamps",
        ));
    }
    let protocol = match config.transport {
        PtpTransport::Udp4 => "1",
        PtpTransport::Udp6 => "2",
        PtpTransport::L2 => "3",
    };
    let profile = match config.profile {
        PtpProfile::Default => "00:1b:19:00:01:00",
        PtpProfile::DefaultP2p => "00:1b:19:00:02:00",
    };
    if desc.field("protocolAddress")? != protocol
        || !desc.field("profileId")?.eq_ignore_ascii_case(profile)
    {
        return Err(PtpError::Incompatible(
            "active PTP transport or profile differs from the configured one",
        ));
    }
    if !matches!(port.field("portState")?, "SLAVE" | "CLIENT")
        || status.field("gmPresent")? != "true"
    {
        return Err(PtpError::Unavailable(
            "port has no active grandmaster".into(),
        ));
    }

    let grandmaster = status.field("gmIdentity")?;
    if !valid_clock_id(grandmaster) || grandmaster.eq_ignore_ascii_case(defaults.clock_id) {
        return Err(PtpError::Incompatible(
            "expected an external grandmaster identity",
        ));
    }
    let utc_offset = match time.field("ptpTimescale")? {
        "1" if time.field("currentUtcOffsetValid")? == "1" => {
            Some(time.number("currentUtcOffset")?)
        }
        "0" if clock.phc_index().is_none() && config.arbitrary_timescale_is_utc => None,
        _ => return Err(PtpError::Incompatible("grandmaster UTC mapping is unknown")),
    };
    let ingress_ns = status.number::<i64>("ingress_time")?;
    let age_ns = clock.now_ns().saturating_sub(ingress_ns);
    if ingress_ns <= 0 || !(-MAX_FUTURE_INGRESS_NS..=MAX_INGRESS_AGE_NS).contains(&age_ns) {
        return Err(PtpError::Unavailable(
            "last PTP Sync ingress is stale or implausible".into(),
        ));
    }

    let (delay_set, delay_key) = match config.profile {
        PtpProfile::Default => ("CURRENT_DATA_SET", "meanPathDelay"),
        PtpProfile::DefaultP2p => ("PORT_DATA_SET", "peerMeanPathDelay"),
    };
    let delay = get(delay_set)?;
    if delay.clock_id != defaults.clock_id
        || (delay_set == "PORT_DATA_SET" && delay.port != port.port)
    {
        return Err(PtpError::Incompatible(
            "path delay reply refers to a different PTP clock or port",
        ));
    }
    let path_delay_ns = delay.number::<f64>(delay_key)?;
    if !path_delay_ns.is_finite() || path_delay_ns <= 0.0 || path_delay_ns >= i64::MAX as f64 {
        return Err(PtpError::Unavailable(
            "a valid positive PTP path delay is required".into(),
        ));
    }

    Ok(PtpHealth {
        timeline: PtpTimeline {
            domain: config.domain,
            profile: config.profile,
            transport: config.transport,
            grandmaster: grandmaster.to_ascii_lowercase(),
            gm_time_base: status.number("gmTimeBaseIndicator")?,
            utc_offset,
        },
        master_offset_ns: status.number("master_offset")?,
        ingress_ns,
        ingress_age: Duration::from_nanos(age_ns.max(0) as u64),
        path_delay_ns: path_delay_ns.ceil() as u64,
        phc_index: clock.phc_index(),
        phc_to_system_us: None,
    })
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::fs::{self, Metadata};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    use super::{parse_report, IngressClock, PtpConfig, PtpError, PtpHealth};
    use crate::external_clock::PtpDiagnostics;
    use crate::phc::linux::{CrossSample, Phc, PhcStep};
    use crate::system_clock::{SystemClockError, SystemTimeSource};
    use crate::{time_provider::now_us, ClockState, TimeSource};
    use sonium_common::config::SyncMode;

    const QUERY_INTERVAL: Duration = Duration::from_secs(1);
    const QUERY_TIMEOUT: Duration = Duration::from_millis(500);
    const PENDING_SYNC_AGE: Duration = Duration::from_millis(1_250);
    const OUTPUT_LIMIT: u64 = 16 * 1024;
    const QUERIES: [&str; 7] = [
        "GET DEFAULT_DATA_SET",
        "GET PORT_PROPERTIES_NP",
        "GET CLOCK_DESCRIPTION",
        "GET CURRENT_DATA_SET",
        "GET PORT_DATA_SET",
        "GET TIME_STATUS_NP",
        "GET TIME_PROPERTIES_DATA_SET",
    ];

    pub(crate) struct Pmc {
        config: PtpConfig,
        binary: &'static Path,
        local_dir: tempfile::TempDir,
        interface_index: u32,
        socket_device: u64,
        socket_inode: u64,
        phc: Option<Phc>,
        limit_us: u64,
    }

    impl Pmc {
        pub fn new(config: PtpConfig, mode: SyncMode, limit_us: u64) -> Result<Self, PtpError> {
            let binary = [
                "/usr/sbin/pmc",
                "/usr/bin/pmc",
                "/usr/local/sbin/pmc",
                "/usr/local/bin/pmc",
            ]
            .into_iter()
            .map(Path::new)
            .find(|path| path.is_file())
            .ok_or_else(|| PtpError::Unavailable("install LinuxPTP's pmc command".into()))?;
            let interface_index = interface_index(&config.interface)?;
            let phc = if mode == SyncMode::PtpHardware {
                let expected = config.clock_device_index().map_err(hardware_error)?;
                Some(Phc::discover(&config.interface, expected).map_err(hardware_error)?)
            } else {
                None
            };
            let socket = socket_metadata(&config.uds_path)?;
            let local_dir = tempfile::Builder::new()
                .prefix("sonium-pmc-")
                .tempdir_in("/tmp")
                .map_err(|error| {
                    PtpError::Unavailable(format!("cannot create pmc client directory: {error}"))
                })?;
            Ok(Self {
                config,
                binary,
                local_dir,
                interface_index,
                socket_device: socket.dev(),
                socket_inode: socket.ino(),
                phc,
                limit_us,
            })
        }

        fn verify_endpoints(&self) -> Result<(), PtpError> {
            let interface_index = interface_index(&self.config.interface).map_err(|error| {
                if self.phc.is_some() {
                    PtpError::Hardware(error.to_string())
                } else {
                    error
                }
            })?;
            if interface_index != self.interface_index {
                return Err(PtpError::Incompatible("the PTP interface was replaced"));
            }
            if let Some(phc) = &self.phc {
                phc.verify(&self.config.interface).map_err(hardware_error)?;
            }
            let socket = socket_metadata(&self.config.uds_path)?;
            if (socket.dev(), socket.ino()) != (self.socket_device, self.socket_inode) {
                return Err(PtpError::Incompatible(
                    "the LinuxPTP management socket was replaced",
                ));
            }
            Ok(())
        }

        pub async fn query(&mut self) -> Result<(PtpHealth, Instant), PtpError> {
            self.verify_endpoints()?;
            let output = tokio::time::timeout(QUERY_TIMEOUT, self.run_pmc())
                .await
                .map_err(|_| PtpError::Unavailable("management query timed out".into()))??;
            self.verify_endpoints()?;
            let output = std::str::from_utf8(&output)
                .map_err(|_| PtpError::Incompatible("invalid pmc output encoding"))?;
            let sample = self
                .phc
                .as_mut()
                .map(Phc::cross_sample)
                .transpose()
                .map_err(hardware_error)?;
            let (read_at, ingress) = match (&self.phc, &sample) {
                (Some(phc), Some(sample)) => (
                    sample.captured_at,
                    IngressClock::Phc {
                        index: phc.index,
                        now_ns: sample.phc_ns,
                    },
                ),
                _ => (
                    Instant::now(),
                    IngressClock::Realtime(now_us().saturating_mul(1_000)),
                ),
            };
            let mut report = parse_report(output, &self.config, ingress)?;
            if let Some(sample) = sample {
                report.phc_to_system_us = Some(self.check_phc_alignment(sample, &report)?);
            }
            let evidence_at = read_at.checked_sub(report.ingress_age).ok_or_else(|| {
                PtpError::Unavailable("invalid monotonic Sync ingress age".into())
            })?;
            Ok((report, evidence_at))
        }

        async fn run_pmc(&self) -> Result<Vec<u8>, PtpError> {
            let client_socket: PathBuf = self.local_dir.path().join("client");
            match fs::remove_file(&client_socket) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(PtpError::Unavailable(format!(
                        "cannot clear pmc client socket: {error}"
                    )));
                }
            }
            let result = async {
                let mut process = Command::new(self.binary)
                    .args(["-u", "-b", "0", "-t", "0", "-d"])
                    .arg(self.config.domain.to_string())
                    .arg("-s")
                    .arg(&self.config.uds_path)
                    .arg("-i")
                    .arg(client_socket)
                    .args(QUERIES)
                    .args(self.phc.as_ref().map(|_| "GET PORT_HWCLOCK_NP"))
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .stdout(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()?;
                let mut output = Vec::new();
                process
                    .stdout
                    .take()
                    .expect("piped pmc stdout")
                    .take(OUTPUT_LIMIT + 1)
                    .read_to_end(&mut output)
                    .await?;
                if output.len() as u64 > OUTPUT_LIMIT {
                    return Err(std::io::Error::other(
                        "management reply exceeded output limit",
                    ));
                }
                let status = process.wait().await?;
                if !status.success() {
                    return Err(std::io::Error::other(format!("pmc exited with {status}")));
                }
                Ok(output)
            }
            .await;
            result
                .map_err(|error| PtpError::Unavailable(format!("management query failed: {error}")))
        }

        fn check_phc_alignment(
            &self,
            sample: CrossSample,
            health: &PtpHealth,
        ) -> Result<u64, PtpError> {
            let utc_offset = health.timeline.utc_offset.ok_or(PtpError::Incompatible(
                "hardware PTP requires a valid PHC-to-UTC offset",
            ))?;
            let uncertainty = sample.uncertainty_us(utc_offset).map_err(hardware_error)?;
            if uncertainty > self.limit_us {
                return Err(PtpError::Hardware(format!(
                    "PHC-to-system error {uncertainty} µs exceeds the {} µs clock budget; check phc2sys",
                    self.limit_us,
                )));
            }
            Ok(uncertainty)
        }

        fn holdover_ptp_uncertainty_us(&mut self, health: &PtpHealth) -> Result<u64, PtpError> {
            let Some(phc) = &mut self.phc else {
                return Ok(health.uncertainty_us());
            };
            phc.verify(&self.config.interface).map_err(hardware_error)?;
            let sample = phc.cross_sample().map_err(hardware_error)?;
            let alignment = self.check_phc_alignment(sample, health)?;
            Ok(health
                .uncertainty_us()
                .saturating_sub(health.phc_to_system_us.unwrap_or(0))
                .saturating_add(alignment))
        }

        pub async fn monitor(
            mut self,
            clock: Arc<SystemTimeSource>,
            initial: PtpHealth,
            initial_evidence_at: Instant,
            diagnostics: Arc<parking_lot::RwLock<PtpDiagnostics>>,
        ) {
            log_health(&initial, &clock, true);
            let mut interval = tokio::time::interval_at(
                tokio::time::Instant::now() + QUERY_INTERVAL,
                QUERY_INTERVAL,
            );
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let holdover = Duration::from_millis(u64::from(self.config.max_holdover_ms));
            let mut drift_baseline = (initial_evidence_at, initial.master_offset_ns);
            let mut drift_ppm = None;
            let mut last_good = initial;
            let (error, warning, discontinuity) = loop {
                interval.tick().await;
                let was_in_holdover = clock.snapshot().state == ClockState::Holdover;
                let (loss, warning) = match self.query().await {
                    Ok((health, _)) if !last_good.same_reference(&health) => {
                        let reason =
                            "PTP grandmaster, time base, or UTC mapping changed".to_owned();
                        break (reason.clone(), reason, true);
                    }
                    Ok((health, _)) if health.ingress_ns < last_good.ingress_ns => {
                        let reason = "PTP Sync ingress moved backwards".to_owned();
                        break (reason.clone(), reason, true);
                    }
                    Ok((health, evidence_at)) if health.ingress_ns > last_good.ingress_ns => {
                        if let Err(error) = clock.poll_ptp(health.uncertainty_us(), evidence_at) {
                            break system_failure(error);
                        }
                        if was_in_holdover {
                            drift_baseline = (evidence_at, health.master_offset_ns);
                            drift_ppm = None;
                        } else if let Some(drift) =
                            estimate_drift_ppm(drift_baseline, evidence_at, health.master_offset_ns)
                        {
                            drift_ppm = Some(drift);
                            drift_baseline = (evidence_at, health.master_offset_ns);
                        }
                        let mut snapshot = PtpDiagnostics::from_health(&health);
                        snapshot.drift_ppm = drift_ppm;
                        *diagnostics.write() = snapshot;
                        log_health(&health, &clock, was_in_holdover);
                        last_good = health;
                        continue;
                    }
                    Ok((health, _)) if health.ingress_age <= PENDING_SYNC_AGE => {
                        if let Err(error) = clock.check_system_continuity(health.uncertainty_us()) {
                            break system_failure(error);
                        }
                        continue;
                    }
                    Ok(_) => {
                        let reason = "No newer PTP Sync ingress".to_owned();
                        (reason.clone(), reason)
                    }
                    Err(error @ PtpError::Unavailable(_)) => {
                        (error.to_string(), error.operator_warning())
                    }
                    Err(error) => break ptp_failure(error),
                };

                // During holdover, verify continuity without feeding the wall
                // clock into the projection or extending PTP evidence.
                let ptp_uncertainty_us = match self.holdover_ptp_uncertainty_us(&last_good) {
                    Ok(delta) => delta,
                    Err(error) => break ptp_failure(error),
                };
                if let Err(error) = clock.holdover(holdover, ptp_uncertainty_us) {
                    break (format!("{loss}; {error}"), warning, is_discontinuity(error));
                }
                {
                    let mut snapshot = diagnostics.write();
                    snapshot.warning = Some(warning);
                    snapshot.drift_ppm = None;
                }
                if !was_in_holdover {
                    tracing::warn!(reason = %loss, uncertainty_us = ?clock.snapshot().uncertainty_us,
                        "PTP entered bounded holdover");
                }
            };
            {
                let mut snapshot = diagnostics.write();
                snapshot.warning = Some(warning);
                snapshot.discontinuity = discontinuity;
                snapshot.drift_ppm = None;
            }
            clock.retire();
            tracing::warn!(%error, "PTP timeline closed");
        }
    }

    fn is_discontinuity(error: SystemClockError) -> bool {
        matches!(
            error,
            SystemClockError::Discontinuity | SystemClockError::TimestampOutOfRange
        )
    }

    fn system_failure(error: SystemClockError) -> (String, String, bool) {
        let reason = error.to_string();
        (reason.clone(), reason, is_discontinuity(error))
    }

    fn estimate_drift_ppm(baseline: (Instant, i64), now: Instant, offset_ns: i64) -> Option<f64> {
        let elapsed = now.checked_duration_since(baseline.0)?;
        (elapsed >= Duration::from_secs(5))
            .then(|| offset_ns.saturating_sub(baseline.1) as f64 / elapsed.as_secs_f64() / 1_000.0)
    }

    fn ptp_failure(error: PtpError) -> (String, String, bool) {
        let discontinuity = matches!(error, PtpError::Discontinuous(_));
        (error.to_string(), error.operator_warning(), discontinuity)
    }

    fn hardware_error(error: anyhow::Error) -> PtpError {
        if error.is::<PhcStep>() {
            PtpError::Discontinuous("A PHC clock step invalidated the playback timeline.")
        } else {
            PtpError::Hardware(format!("{error:#}"))
        }
    }

    fn interface_index(name: &str) -> Result<u32, PtpError> {
        fs::read_to_string(Path::new("/sys/class/net").join(name).join("ifindex"))
            .ok()
            .and_then(|index| index.trim().parse().ok())
            .ok_or_else(|| PtpError::Unavailable(format!("network interface {name} is absent")))
    }

    fn socket_metadata(path: &str) -> Result<Metadata, PtpError> {
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            PtpError::Unavailable(format!("cannot open management socket {path}: {error}"))
        })?;
        // SAFETY: geteuid takes no arguments and cannot mutate process state.
        let uid = unsafe { libc::geteuid() };
        if !metadata.file_type().is_socket() || (metadata.uid() != 0 && metadata.uid() != uid) {
            return Err(PtpError::Incompatible(
                "management endpoint must be a trusted local Unix socket",
            ));
        }
        Ok(metadata)
    }

    fn log_health(health: &PtpHealth, clock: &SystemTimeSource, acquired: bool) {
        let uncertainty_us = clock.snapshot().uncertainty_us;
        if acquired {
            tracing::info!(grandmaster = %health.timeline.grandmaster, domain = health.timeline.domain,
                master_offset_ns = health.master_offset_ns, path_delay_ns = health.path_delay_ns,
                phc_index = ?health.phc_index, phc_to_system_us = ?health.phc_to_system_us,
                ?uncertainty_us, "PTP synchronized");
        } else {
            tracing::debug!(
                master_offset_ns = health.master_offset_ns,
                path_delay_ns = health.path_delay_ns,
                phc_index = ?health.phc_index,
                phc_to_system_us = ?health.phc_to_system_us,
                ?uncertainty_us,
                "PTP observation"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_US: i64 = 1_700_000_000_000_000;
    const REPORT: &str = "
        sending: GET DEFAULT_DATA_SET
        020000.fffe.000001-0 seq 0 RESPONSE MANAGEMENT DEFAULT_DATA_SET
            domainNumber 7
            numberPorts 1
        020000.fffe.000001-1 seq 1 RESPONSE MANAGEMENT PORT_PROPERTIES_NP
            portState SLAVE
            timestamping SOFTWARE
            interface enp1s0
        020000.fffe.000001-1 seq 2 RESPONSE MANAGEMENT CLOCK_DESCRIPTION
            protocolAddress 1 10.0.0.2
            profileId 00:1b:19:00:01:00
        020000.fffe.000001-0 seq 3 RESPONSE MANAGEMENT CURRENT_DATA_SET
            meanPathDelay 1500.5
        020000.fffe.000001-0 seq 4 RESPONSE MANAGEMENT TIME_STATUS_NP
            master_offset -1501
            ingress_time 1699999999750000000
            gmTimeBaseIndicator 0
            gmPresent true
            gmIdentity 020000.fffe.000002
        020000.fffe.000001-0 seq 5 RESPONSE MANAGEMENT TIME_PROPERTIES_DATA_SET
            currentUtcOffsetValid 1
            currentUtcOffset 37
            ptpTimescale 1
    ";

    fn config() -> PtpConfig {
        PtpConfig {
            interface: "enp1s0".into(),
            domain: 7,
            ..Default::default()
        }
    }

    fn parse_software(
        report: &str,
        config: &PtpConfig,
        now_us: i64,
    ) -> Result<PtpHealth, PtpError> {
        parse_report(report, config, IngressClock::Realtime(now_us * 1_000))
    }

    #[test]
    fn hardware_requires_daemon_and_kernel_agreement_and_uses_phc_ingress() {
        let report = REPORT.replace("timestamping SOFTWARE", "timestamping HARDWARE")
            + "        020000.fffe.000001-1 seq 6 RESPONSE MANAGEMENT PORT_HWCLOCK_NP\n            phcIndex 3\n            flags 0\n";
        let clock = IngressClock::Phc {
            index: 3,
            now_ns: NOW_US * 1_000,
        };
        let good = parse_report(&report, &config(), clock).unwrap();
        assert_eq!(good.phc_index, Some(3));
        assert_eq!(good.ingress_age, Duration::from_millis(250));
        for wrong in [
            report.replace("phcIndex 3", "phcIndex 4"),
            report.replace("flags 0", "flags 1"),
            report.replace("timestamping HARDWARE", "timestamping SOFTWARE"),
            report.replace("ptpTimescale 1", "ptpTimescale 0"),
        ] {
            assert!(matches!(
                parse_report(&wrong, &config(), clock),
                Err(PtpError::Incompatible(_))
            ));
        }
        let phc_far_ahead = IngressClock::Phc {
            index: 3,
            now_ns: NOW_US * 1_000 + 37_000_000_000,
        };
        assert!(matches!(
            parse_report(&report, &config(), phc_far_ahead),
            Err(PtpError::Unavailable(_))
        ));
    }

    #[test]
    fn verified_report_keeps_signed_offset_and_rounds_uncertainty_up() {
        let health = parse_software(REPORT, &config(), NOW_US).unwrap();
        assert_eq!(health.timeline.domain, 7);
        assert_eq!(health.timeline.grandmaster, "020000.fffe.000002");
        assert_eq!(health.timeline.utc_offset, Some(37));
        assert_eq!(health.master_offset_ns, -1501);
        assert_eq!(health.path_delay_ns, 1501);
        assert_eq!(health.uncertainty_us(), 4);
        assert_eq!(health.ingress_age, Duration::from_millis(250));
        assert_eq!(health.ingress_ns, 1_699_999_999_750_000_000);
    }

    #[test]
    fn rejects_wrong_port_or_transport_as_incompatible() {
        for report in [
            REPORT.replace("SOFTWARE", "HARDWARE"),
            REPORT.replace("interface enp1s0", "interface enp2s0"),
            REPORT.replace("domainNumber 7", "domainNumber 8"),
            REPORT.replace("numberPorts 1", "numberPorts 2"),
            REPORT.replace("protocolAddress 1", "protocolAddress 2"),
            REPORT.replace("profileId 00:1b:19:00:01:00", "profileId 00:1b:19:00:02:00"),
        ] {
            assert!(matches!(
                parse_software(&report, &config(), NOW_US),
                Err(PtpError::Incompatible(_))
            ));
        }
    }

    #[test]
    fn default_p2p_uses_the_selected_ports_peer_delay() {
        let output = REPORT
            .replace("protocolAddress 1 10.0.0.2", "protocolAddress 3 2:0:0:0:0:1")
            .replace("profileId 00:1b:19:00:01:00", "profileId 00:1b:19:00:02:00")
            .replace("020000.fffe.000001-0 seq 3 RESPONSE MANAGEMENT CURRENT_DATA_SET\n            meanPathDelay 1500.5",
                     "020000.fffe.000001-1 seq 3 RESPONSE MANAGEMENT PORT_DATA_SET\n            peerMeanPathDelay 350");
        let mut config = config();
        config.profile = PtpProfile::DefaultP2p;
        config.transport = PtpTransport::L2;
        assert_eq!(
            parse_software(&output, &config, NOW_US)
                .unwrap()
                .path_delay_ns,
            350
        );
    }

    #[test]
    fn rejects_missing_grandmaster_or_stale_ingress() {
        assert!(matches!(
            parse_software(
                &REPORT.replace("gmPresent true", "gmPresent false"),
                &config(),
                NOW_US
            ),
            Err(PtpError::Unavailable(_))
        ));
        assert!(matches!(
            parse_software(REPORT, &config(), NOW_US + 5_000_000),
            Err(PtpError::Unavailable(_))
        ));
    }

    #[test]
    fn identity_and_time_base_must_both_stay_the_same() {
        let original = parse_software(REPORT, &config(), NOW_US).unwrap();
        for report in [
            REPORT.replace(
                "gmIdentity 020000.fffe.000002",
                "gmIdentity 020000.fffe.000005",
            ),
            REPORT.replace("gmTimeBaseIndicator 0", "gmTimeBaseIndicator 1"),
            REPORT.replace("currentUtcOffset 37", "currentUtcOffset 38"),
        ] {
            assert!(!original.same_reference(&parse_software(&report, &config(), NOW_US).unwrap()));
        }
    }

    #[test]
    fn arbitrary_timescale_requires_an_operator_utc_declaration() {
        let output = REPORT.replace("ptpTimescale 1", "ptpTimescale 0");
        let mut config = config();
        assert!(parse_software(&output, &config, NOW_US).is_err());
        config.arbitrary_timescale_is_utc = true;
        assert_eq!(
            parse_software(&output, &config, NOW_US)
                .unwrap()
                .timeline
                .utc_offset,
            None
        );
    }

    #[test]
    fn read_only_management_reply_cannot_verify_the_timestamp_mode() {
        let output = REPORT.replace(
            "RESPONSE MANAGEMENT PORT_PROPERTIES_NP",
            "RESPONSE MANAGEMENT_ERROR_STATUS",
        );
        let error = parse_software(&output, &config(), NOW_US).unwrap_err();
        assert!(error.to_string().contains("local read/write socket"));
    }

    #[test]
    fn rejects_unknown_timescale_and_mixed_responders() {
        for report in [
            REPORT.replace("currentUtcOffsetValid 1", "currentUtcOffsetValid 0"),
            REPORT.replace("ptpTimescale 1", "ptpTimescale 0"),
            REPORT.replace("020000.fffe.000001-0 seq 3", "020000.fffe.000003-0 seq 3"),
        ] {
            assert!(matches!(
                parse_software(&report, &config(), NOW_US),
                Err(PtpError::Incompatible(_))
            ));
        }
    }
}
