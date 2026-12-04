# Clock Synchronization

Sonium defaults to its native client/server clock exchange. It works on
conventional Ethernet and Wi-Fi without external time services. The current implementation,
measured baseline, and future system and PTP work are documented in the
[multi-clock synchronization plan](./clock-synchronization-plan.md).

## Native clock

The client sends time probes on its TCP control connection. The server reports
the difference between its receipt timestamp and the client's send timestamp.
The client subtracts half the measured round trip and feeds the result to a
Kalman filter that estimates the server offset and relative clock drift. UDP
media sessions also use a separate UDP time-probe socket. Unequal one-way
delays bias the estimate on either probe path.

On a single machine, the client's `--on-server` option (or automatic
recognition of a local server address) bypasses network offset estimation and
uses the shared OS clock as its reference.

## Reference time and playback

The timestamp in each audio chunk is a server wall-clock timestamp. The
client adds the configured buffering delay and latency adjustments to derive
its presentation deadline. The native `TimeSource` exposes a typed server
reference reading paired with a local monotonic observation and separately
provides the current time used for playback scheduling. The wall-clock
scheduling path can still be affected by wall-clock steps.

Native clients schedule using their own measured offset to the server.

The output device's sample clock runs independently. CPAL playback maintains
prefill, handles underruns, and uses format-dependent drift correction. The
Sync Monitor reports reference offset, offset-to-group, jitter, buffer depth,
and estimated software playout and callback timing. Use simultaneous
multichannel capture to measure playback alignment between physical devices.

## System clock mode

Set `[sync]` with `mode = "system"` in the server and any clients that
should schedule directly against their OS clocks. The host clock needs
external discipline. Sonium queries Linux `adjtimex` in read-only mode and
uses its maximum-error estimate with the local capture and mapping error.
Windows and macOS currently report unknown system clock health and use the
native mode when it is configured.

The server stamps media, time-probe replies, and announcement deadlines on
the same Unix presentation timeline. A system client verifies the server's
versioned clock marker and uses the full offset range permitted by each TCP
round trip to check alignment within ±20 ms. Probe results qualify the
timeline without changing the client's offset. Existing native clients still
use Sonium's time exchange with a system-mode server. Updated native clients
also use the exchange on the same host when they receive the system clock
marker.

Presentation time advances from a local monotonic clock. A monitoring task
samples wall time and applies bounded corrections of up to 500 µs per
second. The callback-driven CPAL path uses monotonic reads and atomic validity
deadlines. It stops consuming scheduled audio when either clock bound expires.
A wall step of more than 50 ms, a sampling gap over 2 seconds, or unavailable
OS discipline ends the timeline. Sonium closes playback sessions and opens
a new presentation generation after an authorized clock qualifies. The
control API stays available. Clients reconnect with a fresh mapping and
empty playback buffers. An inconclusive TCP probe leaves the last verified
alignment in place for at most 5 seconds.

Check an external time service independently, for example with
`chronyc tracking` when Chrony is installed. The LinuxPTP setup below covers software and hardware PTP.

## Software PTP on Linux

Set `mode = "ptp_software"` on the Sonium server and on every client that
should schedule directly against PTP. On each of those hosts, run a
single-port `ptp4l` follower on the wired network. The follower uses software
timestamps and disciplines the host's system clock. Stop other daemons from
disciplining that clock while the follower is active. Sonium consumes the
disciplined Unix clock through its monotonic playback projection.

An example follower configuration in `/etc/linuxptp/sonium-follower.cfg`:

```ini
[global]
clientOnly       1
free_running     0
time_stamping    software
domainNumber     7
network_transport UDPv4
delay_mechanism  E2E
uds_address      /var/run/ptp/ptp4l
uds_file_mode    0660
```

Use a Sync interval of one second or less on the grandmaster. Start and
supervise `ptp4l` externally with that configuration and the
interface selected in Sonium, for example
`ptp4l -i enp1s0 -f /etc/linuxptp/sonium-follower.cfg -m`. For the IEEE 1588
default peer-to-peer profile on Layer 2, use `delay_mechanism P2P` and
`network_transport L2` on the PTP network and select `profile = "default_p2p"`
and `transport = "l2"` in Sonium. For UDPv6, select `network_transport UDPv6`
and `transport = "udp6"`.

LinuxPTP exposes the active port's timestamping mode through
`PORT_PROPERTIES_NP` on its local read/write management socket. Sonium runs
fixed GET requests using `pmc` from a standard system binary directory. Grant
socket access only to trusted service accounts. Keep the socket owned by
root or Sonium's service user, with the management directory inaccessible to
untrusted writers. LinuxPTP needs to be able to reply to Sonium's private
client socket under `/tmp`. The services must share the relevant filesystem
and network namespaces. Sonium itself can run unprivileged.

Use a trusted external grandmaster. A PTP-timescale grandmaster must
advertise a valid UTC offset. An externally disciplined software grandmaster
that advertises an arbitrary timescale can be used when you verify that its
timescale is UTC and explicitly set `arbitrary_timescale_is_utc = true` on
all Sonium peers using it. The Sonium PTP provider supports follower ports.
UDP deployments need their configured multicast path and UDP ports 319 and
320. Layer 2 PTP stays on its Ethernet segment. Routing, VLAN boundaries,
switch filtering, and Wi-Fi can change the timing and availability of PTP.

Sonium checks the live port, timestamping mode, configured domain, profile,
network transport, grandmaster, and age of the last software Sync packet.
It logs the measured signed offset, path delay, and local uncertainty
estimate. The estimate includes path asymmetry allowance and OS clock and
projection error. Validate actual clock and playback accuracy with
independent measurements. For P2P, the reported delay is the follower's
peer link delay.

A brief loss of fresh PTP evidence can keep existing sessions running on the
last verified monotonic projection. The holdover deadline is measured from
the last actual Sync ingress, with an assumed 500 ppm uncertainty growth.
A wall-clock step, failed OS clock health check, changed PTP identity, or
expired deadline closes the timeline. Fresh Sync from the same reference
can recover within holdover. After closure, the server can activate an
authorized fallback or wait for the configured reference to qualify again.
Clients reconnect to the resulting presentation generation.

Direct PTP peers must agree on the domain, grandmaster, time-base indicator,
UTC mapping, profile, and transport. LinuxPTP can report time-base zero when
the profile supplies no indicator. Native peers can still use the Sonium
clock exchange against the server's Unix timeline. Media transport selection
and device drift correction remain independent from clock acquisition.

- [LinuxPTP ptp4l options and settings](https://www.linuxptp.org/documentation/ptp4l/)
- [LinuxPTP management client](https://www.linuxptp.org/documentation/pmc/)

## Hardware PTP on Linux

Choose `ptp_hardware` for a LinuxPTP follower with a hardware-timestamping
NIC, an accessible PTP Hardware Clock (PHC), and a grandmaster advertising a
valid PTP-to-UTC offset. Start from the [software follower example](#software-ptp-on-linux)
and set `time_stamping hardware` in `ptp4l`. Run `phc2sys` separately to
discipline `CLOCK_REALTIME` from the NIC's PHC. For the example interface,
domain, and management socket, the two daemon commands are:

```bash
ptp4l -i enp1s0 -f /etc/linuxptp/sonium-hardware.cfg -m
phc2sys -s enp1s0 -c CLOCK_REALTIME -w -n 7 -z /var/run/ptp/ptp4l -m
```

Run these commands under external service supervision with the permissions
the daemons require. Give `phc2sys` sole responsibility for disciplining the
system clock. Its `-w` mode gets the UTC offset from `ptp4l`. Sonium needs
read access to the PHC character device and access to the permission-restricted
LinuxPTP management socket described above.

Sonium discovers the interface-associated device with the Linux ethtool
timestamping query and verifies that `ptp4l` is running hardware timestamps on
that port using the same PHC. `clock_device = "auto"` follows the kernel
association at startup. An explicit device such as `"/dev/ptp2"` requires both
the kernel and LinuxPTP to report that same device. A replacement interface,
a missing or replaced PHC device, a PHC clock step, or a PHC-to-system phase
error outside the configured budget retires the active timeline. Holdover
requires fresh checks of PHC continuity and the combined error from the PHC,
system clock, and monotonic projection.

The implementation uses Strategy A, a PHC-disciplined system clock. Sonium
reads `/dev/ptpN` with Linux's dynamic clock API to verify Sync ingress age
and the measured PHC-to-UTC phase. The monitor adds this latter error to
its clock uncertainty estimate. Playback uses the existing monotonic Unix
projection. Strategy B would use direct PHC scheduling and needs comparative
cross-timestamp and playback measurements before adoption.

### Hardware validation procedure

On a wired lab network, verify the NIC with `ethtool -T enp1s0`, then query
`PORT_PROPERTIES_NP`, `PORT_HWCLOCK_NP`, and `TIME_STATUS_NP` on the configured
management socket. Check that the reported PHC, port state, and grandmaster
match the deployment and that `phc2sys` has converged. Compare Sonium's
PHC-to-system estimate with a separate PHC measurement, accounting for the
advertised UTC offset. Exercise a link interruption, a daemon restart, a
grandmaster change, and PHC removal. Record timing uncertainty, recovery
time, and underruns. Measure inter-client playback independently with
simultaneous audio capture.

A guest or container must expose the matching Linux device and interface
capabilities to qualify. Test with the actual device passthrough and driver
configuration that will run Sonium. Hardware PTP capability on the NIC does
not establish the clock accuracy of the DAC.

- [Linux PTP hardware clock interface](https://docs.kernel.org/driver-api/ptp.html)
- [LinuxPTP phc2sys setup](https://www.linuxptp.org/documentation/phc2sys/)

The `timezone` setting controls the display and logging timezone. Sonium
presentation timestamps use Unix/POSIX microseconds.

## Fallback and mixed-clock groups

Each server session uses one presentation generation. Its initial
`ServerSettings` advertises the generation, effective provider, and UDP
media identity when applicable. At a transition the server closes the
old sessions, discards media stamped under the old generation, and
cancels announcements with deadlines in that generation. Clients
reconnect, verify timing, and refill their buffers. When no configured
provider is healthy, the server pauses playback admissions and retries
clock acquisition while keeping its control service available. If no
provider qualifies during startup, the server exits with an error.

With an explicit fallback list, each provider must qualify on its own.
PTP software requires software timestamps on a live follower port.
PTP hardware requires hardware timestamps and the associated PHC. Listing
both modes does not reconfigure LinuxPTP. When a fallback is running,
`recovery_stable_ms` controls how long a preferred, healthy provider must
qualify before taking over. `auto_recover = false` keeps the running fallback
until it fails or the process restarts.

| Client path | Mapping to the server's presentation timeline |
| --- | --- |
| Direct PTP | Verify matching PTP identity and confirm alignment via TCP timing probes. |
| Direct system | Use the disciplined local OS clock and verify alignment via TCP timing probes. |
| Native | Estimate the offset from the native time exchange. A client bridging a projected timeline uses a local monotonic clock and stops playback when its probe lease expires. |

The native fallback server anchors a new monotonic Unix timeline. Native
clients can map to that timeline even when their OS clock offsets differ.
Only the ordinary native server emits UDP time echoes.
A direct-clock client that cannot qualify the server timeline tries its
own authorized alternatives on a new connection. The server does not
instruct a client to change its clock provider.

Client health reports carry a timing-uncertainty estimate when probe
evidence is available. The estimate reflects the network timing path and
local clock evidence. The low-latency f32 callback separately tracks
audio sample drift against DAC deadlines, caps its resample rate, and
reports the applied correction in ppm. The [Rubato resampler contract](https://docs.rs/rubato/0.15.0/rubato/trait.Resampler.html)
defines the ratio as output rate divided by input rate.

## Clock diagnostics

Open **Admin → Health** for the server's active reference, PTP identity and
hardware diagnostics, recovery state, and recent fallback history. **Admin →
Config** shows the running clock settings next to the TOML editor. An admin
can change `sync.mode`, `sync.ptp.interface`, and `sync.ptp.clock_device`
there. Clock changes take effect after restart.

The Sync Monitor shows timing uncertainty, network jitter, buffer occupancy,
software playout estimates, and deadline misses. The playout percentiles use
the difference between scheduled chunk time and the callback's predicted
output time. The callback counts a deadline miss and discards the chunk
when its entire playout window has elapsed before dequeue. Audio device drift is an estimate
over four seconds from the backend's predicted playback timestamps against
nominal sample cadence. Applied resampling correction is shown separately.
Use simultaneous audio capture for acoustic timing measurements. [CPAL output timestamps](https://docs.rs/cpal/0.15.3/cpal/struct.OutputStreamTimestamp.html)

The viewer-authenticated `GET /api/status` includes `clock` with configured
and effective modes, provider availability, recent fallback transitions, and
reference measurements. `last_sync_age_ms` measures elapsed time since the
last accepted reference observation. In holdover, `holdover_ms` measures
elapsed time from that same observation. The Linux kernel offset and
frequency correction describe the reported system clock discipline. The
PTP drift estimate tracks recent change in the observed grandmaster offset.
Missing estimates are null in the server snapshot or omitted in older
client health reports. [Linux clock discipline fields](https://man7.org/linux/man-pages/man2/adjtimex.2.html)

| Prometheus metric | Interpretation |
| --- | --- |
| `sonium_clock_{offset,uncertainty,holdover}_seconds` | Reference phase offset, error estimate, and holdover age |
| `sonium_clock_drift_ppm` | Observed change in PTP reference offset |
| `sonium_clock_frequency_correction_ppm` | Linux kernel frequency adjustment |
| `sonium_clock_synchronized` | 1 for a verified external reference, 0 for native, holdover, or unavailable |
| `sonium_clock_fallback_total`, `sonium_clock_discontinuities_total` | Process totals for movement down the fallback list and discontinuities that retired playback |
| `sonium_ptp_path_delay_seconds` | Path delay reported by LinuxPTP |
| `sonium_client_clock_uncertainty_seconds` | Client estimate of its mapping to the presentation clock |
| `sonium_audio_playout_error_seconds` | Client P95 software estimate when callback observations were reported |
| `sonium_audio_device_drift_ppm`, `sonium_audio_resampling_correction_ppm` | Estimated device rate error and applied resampling adjustment |
| `sonium_audio_deadline_misses_total` | Process-wide count of reported callback deadline misses |

Reference metrics carry no client, generation, or grandmaster labels. Client
gauges use the existing client and transport labels and are removed when a
session disconnects. Unknown estimates are omitted. Older receivers keep
their existing health report format through the initial settings negotiation.

See [Clock and playback validation](./clock-validation.md) for deployment
scenarios, the loopback soak, and calibrated hardware checks.

## Troubleshooting

If one client is out of sync, compare its jitter, buffer depth, and playout
timing with another client in the Sync Monitor. Check the network link for
loss or asymmetry. Use the per-client latency offset to compensate for a
consistent output delay, such as a Bluetooth sink, after measuring it.

[Linux clock discipline interface](https://man7.org/linux/man-pages/man2/adjtimex.2.html)

## GroupSync (legacy, telemetry only)

Since 0.1.93 the server no longer broadcasts `GroupSync` and clients ignore it.
Earlier releases asked every client to pull its clock offset towards the median
of the group, which re-introduced the clock differences that the NTP-style
exchange removes. Each client now plays on its own measured server offset, which
is what keeps a group in sync.
