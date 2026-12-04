//! Read-only Linux PHC and NIC timestamping evidence.

const NS_PER_SECOND: i64 = 1_000_000_000;
const MAX_READ_SPAN_NS: i64 = 5_000_000;

// SOF_TIMESTAMPING_TX_HARDWARE | RX_HARDWARE | RAW_HARDWARE.
const HARDWARE_TIMESTAMPING: u32 = (1 << 0) | (1 << 2) | (1 << 6);

#[derive(Clone, Copy)]
struct TimestampInfo {
    so_timestamping: u32,
    phc_index: i32,
    tx_types: u32,
    rx_filters: u32,
}

impl TimestampInfo {
    fn select(self, expected: Option<u32>) -> Result<u32, &'static str> {
        if self.so_timestamping & HARDWARE_TIMESTAMPING != HARDWARE_TIMESTAMPING
            || self.tx_types & !1 == 0
            || self.rx_filters & !1 == 0
        {
            return Err("the NIC does not report usable hardware timestamping for TX and RX");
        }
        let index =
            u32::try_from(self.phc_index).map_err(|_| "the NIC exposes no associated PHC")?;
        if expected.is_some_and(|expected| index != expected) {
            return Err("the NIC's PHC does not match the selected device");
        }
        Ok(index)
    }
}

/// Worst error within the system-clock bracket, after converting PHC time
/// from the PTP timescale to UTC using the grandmaster's advertised offset.
fn alignment_uncertainty_us(
    phc_ns: i64,
    utc_before_ns: i64,
    utc_after_ns: i64,
    utc_offset: i16,
) -> Option<u64> {
    let span = utc_after_ns.checked_sub(utc_before_ns)?;
    if !(0..=MAX_READ_SPAN_NS).contains(&span) {
        return None;
    }
    let phc_utc = i128::from(phc_ns) - i128::from(utc_offset) * i128::from(NS_PER_SECOND);
    let error = phc_utc
        .abs_diff(i128::from(utc_before_ns))
        .max(phc_utc.abs_diff(i128::from(utc_after_ns)));
    Some(u64::try_from(error.div_ceil(1_000)).unwrap_or(u64::MAX))
}

fn phc_progress_is_continuous(
    previous_ns: i64,
    current_ns: i64,
    elapsed_min_ns: i64,
    elapsed_max_ns: i64,
) -> bool {
    let Some(progress_ns) = current_ns
        .checked_sub(previous_ns)
        .filter(|value| *value >= 0)
    else {
        return false;
    };
    // Allow the oscillator to differ by 500 ppm plus a 1 ms phase tolerance.
    let tolerance_ns = 1_000_000 + elapsed_max_ns / 2_000;
    let expected =
        elapsed_min_ns.saturating_sub(tolerance_ns)..=elapsed_max_ns.saturating_add(tolerance_ns);
    expected.contains(&progress_ns)
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::fs::{self, File, Metadata};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result};

    use super::{
        alignment_uncertainty_us, phc_progress_is_continuous, TimestampInfo, MAX_READ_SPAN_NS,
        NS_PER_SECOND,
    };

    const ETHTOOL_GET_TS_INFO: u32 = 0x41;
    const CLOCKFD: libc::clockid_t = 3;

    // Linux UAPI struct ethtool_ts_info, including its reserved arrays.
    #[repr(C)]
    struct EthtoolTsInfo {
        cmd: u32,
        so_timestamping: u32,
        phc_index: i32,
        tx_types: u32,
        tx_reserved: [u32; 3],
        rx_filters: u32,
        rx_reserved: [u32; 3],
    }

    pub(crate) struct Phc {
        pub index: u32,
        device: PathBuf,
        file: File,
        device_identity: (u64, u64, u64),
        previous: Option<CrossSample>,
    }

    #[derive(Clone, Copy)]
    pub(crate) struct CrossSample {
        pub captured_at: Instant,
        completed_at: Instant,
        pub phc_ns: i64,
        utc_before_ns: i64,
        utc_after_ns: i64,
    }

    impl CrossSample {
        pub fn uncertainty_us(&self, utc_offset: i16) -> Result<u64> {
            alignment_uncertainty_us(
                self.phc_ns,
                self.utc_before_ns,
                self.utc_after_ns,
                utc_offset,
            )
            .context("the PHC-to-system sample crossed a wall-clock step or had a wide read span")
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("a PHC clock step invalidated the playback timeline")]
    pub(crate) struct PhcStep;

    impl Phc {
        pub fn discover(interface: &str, expected: Option<u32>) -> Result<Self> {
            let capabilities = capabilities(interface)?;
            let index = capabilities.select(expected).map_err(anyhow::Error::msg)?;
            let device = PathBuf::from(format!("/dev/ptp{index}"));
            let registered = fs::symlink_metadata(&device)
                .with_context(|| format!("cannot find PHC {}", device.display()))?;
            verify_device(index, &registered)?;
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
                .open(&device)
                .with_context(|| format!("cannot read PHC {}", device.display()))?;
            let metadata = file.metadata()?;
            anyhow::ensure!(
                metadata.file_type().is_char_device()
                    && device_identity(&metadata) == device_identity(&registered),
                "PHC {} changed while opening it",
                device.display()
            );
            let phc = Self {
                index,
                device,
                file,
                device_identity: device_identity(&metadata),
                previous: None,
            };
            phc.verify(interface)?;
            // Verify the actual clock API on the selected char device.
            clock_now_ns(phc.clock_id()).context("cannot read the selected PHC clock")?;
            Ok(phc)
        }

        pub fn verify(&self, interface: &str) -> Result<()> {
            capabilities(interface)?
                .select(Some(self.index))
                .map_err(anyhow::Error::msg)?;
            let current = fs::symlink_metadata(&self.device)
                .with_context(|| format!("PHC {} was removed", self.device.display()))?;
            anyhow::ensure!(
                device_identity(&current) == self.device_identity,
                "PHC {} was replaced",
                self.device.display()
            );
            verify_device(self.index, &current)
        }

        fn clock_id(&self) -> libc::clockid_t {
            ((!self.file.as_raw_fd()) << 3) | CLOCKFD
        }

        pub fn cross_sample(&mut self) -> Result<CrossSample> {
            let captured_at = Instant::now();
            let utc_before_ns = clock_now_ns(libc::CLOCK_REALTIME)?;
            let phc_ns = clock_now_ns(self.clock_id()).context("cannot read the PHC clock")?;
            let utc_after_ns = clock_now_ns(libc::CLOCK_REALTIME)?;
            let completed_at = Instant::now();
            anyhow::ensure!(
                completed_at.duration_since(captured_at)
                    <= Duration::from_nanos(MAX_READ_SPAN_NS as u64),
                "the PHC-to-system sample exceeded its measurement window"
            );
            if let Some(previous) = self.previous {
                let elapsed_min = captured_at.saturating_duration_since(previous.completed_at);
                let elapsed_max = completed_at.saturating_duration_since(previous.captured_at);
                anyhow::ensure!(
                    phc_progress_is_continuous(
                        previous.phc_ns,
                        phc_ns,
                        elapsed_ns(elapsed_min),
                        elapsed_ns(elapsed_max)
                    ),
                    PhcStep
                );
            }
            let sample = CrossSample {
                captured_at,
                completed_at,
                phc_ns,
                utc_before_ns,
                utc_after_ns,
            };
            self.previous = Some(sample);
            Ok(sample)
        }
    }

    fn device_identity(metadata: &Metadata) -> (u64, u64, u64) {
        (metadata.dev(), metadata.ino(), metadata.rdev())
    }

    fn verify_device(index: u32, metadata: &Metadata) -> Result<()> {
        anyhow::ensure!(
            metadata.file_type().is_char_device(),
            "the PHC path is not a character device"
        );
        let sysfs = fs::read_to_string(format!("/sys/class/ptp/ptp{index}/dev"))
            .context("the kernel's PHC device registration is unavailable")?;
        let (major, minor) = sysfs
            .trim()
            .split_once(':')
            .context("malformed PHC device registration")?;
        anyhow::ensure!(
            (major.parse::<u32>()?, minor.parse::<u32>()?)
                == (libc::major(metadata.rdev()), libc::minor(metadata.rdev())),
            "the PHC device number does not match its kernel registration"
        );
        Ok(())
    }

    pub(crate) fn hardware_timestamping(interface: &str) -> Option<bool> {
        capabilities(interface)
            .ok()
            .map(|caps| caps.select(None).is_ok())
    }

    fn capabilities(interface: &str) -> Result<TimestampInfo> {
        anyhow::ensure!(
            interface.len() < libc::IFNAMSIZ,
            "the PTP interface name is too long"
        );
        // SAFETY: socket creates an owned descriptor on success and does not
        // borrow any Rust value.
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot create ethtool query socket");
        }
        // SAFETY: fd is owned, newly created, and passed to OwnedFd exactly once.
        let socket = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut info = EthtoolTsInfo {
            cmd: ETHTOOL_GET_TS_INFO,
            so_timestamping: 0,
            phc_index: -1,
            tx_types: 0,
            tx_reserved: [0; 3],
            rx_filters: 0,
            rx_reserved: [0; 3],
        };
        // SAFETY: a zeroed ifreq is valid; we initialize the name and data
        // pointer for the specific GET_TS_INFO ioctl below.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        for (target, byte) in request.ifr_name.iter_mut().zip(interface.bytes()) {
            *target = byte as libc::c_char;
        }
        request.ifr_ifru.ifru_data = (&mut info as *mut EthtoolTsInfo).cast();
        // SAFETY: the request points to the exact kernel ABI structures for a
        // read-only ethtool query, and both objects live across the syscall.
        if unsafe { libc::ioctl(socket.as_raw_fd(), libc::SIOCETHTOOL as _, &mut request) } < 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("cannot inspect hardware timestamping on {interface}"));
        }
        Ok(TimestampInfo {
            so_timestamping: info.so_timestamping,
            phc_index: info.phc_index,
            tx_types: info.tx_types,
            rx_filters: info.rx_filters,
        })
    }

    fn elapsed_ns(duration: Duration) -> i64 {
        i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
    }

    fn clock_now_ns(clock_id: libc::clockid_t) -> Result<i64> {
        let mut timestamp = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: timestamp is a writable timespec and the clock FD, if any,
        // remains open in Phc for the entire request.
        if unsafe { libc::clock_gettime(clock_id, &mut timestamp) } < 0 {
            return Err(std::io::Error::last_os_error()).context("clock_gettime failed");
        }
        anyhow::ensure!(
            (0..NS_PER_SECOND as _).contains(&timestamp.tv_nsec),
            "clock returned invalid nanoseconds"
        );
        let ns = i128::from(timestamp.tv_sec) * i128::from(NS_PER_SECOND)
            + i128::from(timestamp.tv_nsec);
        i64::try_from(ns).context("clock is outside the supported nanosecond range")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_phc_must_match_complete_kernel_timestamp_capabilities() {
        let caps = TimestampInfo {
            so_timestamping: HARDWARE_TIMESTAMPING,
            phc_index: 3,
            tx_types: 2,
            rx_filters: 2,
        };
        assert_eq!(caps.select(None), Ok(3));
        assert_eq!(caps.select(Some(3)), Ok(3));
        assert!(caps.select(Some(2)).is_err());

        for invalid in [
            TimestampInfo {
                phc_index: -1,
                ..caps
            },
            TimestampInfo {
                so_timestamping: HARDWARE_TIMESTAMPING & !1,
                ..caps
            },
            TimestampInfo {
                tx_types: 1,
                ..caps
            },
            TimestampInfo {
                rx_filters: 1,
                ..caps
            },
        ] {
            assert!(invalid.select(None).is_err());
        }
    }

    #[test]
    fn phc_clock_progress_rejects_steps_even_within_an_absolute_phase_budget() {
        assert!(phc_progress_is_continuous(
            1_000_000_000,
            2_000_500_000,
            999_999_000,
            1_000_001_000
        ));
        assert!(!phc_progress_is_continuous(
            1_000_000_000,
            2_070_000_000,
            999_999_000,
            1_000_001_000
        ));
        assert!(!phc_progress_is_continuous(
            1_000_000_000,
            999_999_999,
            999_999_000,
            1_000_001_000
        ));
    }

    #[test]
    fn utc_offset_and_read_span_produce_a_conservative_alignment_estimate() {
        let utc = 1_700_000_000_000_000_000;
        let phc = utc + 37_000_000_000 - 1_200;
        assert_eq!(alignment_uncertainty_us(phc, utc, utc + 600, 37), Some(2));
        assert_eq!(
            alignment_uncertainty_us(phc, utc, utc + 600, 36),
            Some(999_999)
        );
        assert_eq!(alignment_uncertainty_us(phc, utc + 600, utc, 37), None);
        assert_eq!(
            alignment_uncertainty_us(phc, utc, utc + 6_000_000, 37),
            None
        );
    }
}
