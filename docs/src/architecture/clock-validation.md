# Clock and playback validation

Record reference alignment, software playout estimates, and measured audio
on separate lines. A synchronized clock can still feed a late audio callback
or a device with a different sample rate.

## Deployment scenarios

Select modes and transports independently in
[Configuration](../getting-started/configuration.md). The table lists manual
deployment scenarios. Versioned operating presets are scheduled for Phase 8.

| Deployment | Clock and media setup | Required validation |
| --- | --- | --- |
| Multi-room on an ordinary LAN | Native clock with TCP and the existing audio buffer | Verify uninterrupted playback with the actual devices, network, and buffer. Repeat Ethernet and Wi-Fi runs independently. |
| Externally disciplined Linux hosts | System clock with TCP. Native peers can bridge the server timeline. | Verify Linux clock discipline and uncertainty on each direct-timing host. Confirm compatible probes, then exercise loss of discipline and any authorized fallback. |
| Wired LinuxPTP with software timestamps | Software PTP follower on each direct-timing host. Start with TCP or use RTP/UDP when the LAN meets the media requirements. | Verify domain, profile, grandmaster, transport, follower state, and fresh Sync messages. Exercise mixed native and direct PTP clients. |
| Wired LinuxPTP with hardware timestamps | Hardware PTP follower, usable NIC PHC, and system clock discipline through `phc2sys`. Test TCP and RTP/UDP separately. | Verify the PHC index and read access on each host, confirm UTC conversion and PHC-to-system alignment, then run calibrated audio tests. |
| Lossy network | Native or a qualified external reference with the experimental Sonium-native RIST transport. | Verify recovery counters, loss bursts, and deadline misses under representative impairment. Tune buffer and clock policy independently. |

On macOS and Windows, use native mode for playback. A native client can bridge
a verified external server timeline without a local PTP daemon. On Linux,
use a single owner of system clock discipline. Software PTP disciplines
the system clock through `ptp4l`. Hardware PTP requires a compatible NIC and
driver, an accessible PHC, and `phc2sys` to discipline system time from that
PHC. Keep the installed Sonium service account unprivileged and grant it
only the required read access. [LinuxPTP tools](https://www.linuxptp.org/documentation/) · [Linux PHC API](https://docs.kernel.org/driver-api/ptp.html)

### Virtualized and routed deployments

Verify the reference and media paths separately across switches, VLANs,
firewall policies, routed links, and virtual switches. Layer 2 PTP stays on
the Ethernet segment. A UDP PTP configuration also needs a working multicast
path for the chosen profile. Keep the deployed timescale, profile, domain,
and grandmaster consistent when qualifying direct PTP peers. [Clock and PTP configuration](./sync.md)

On Proxmox, measure the host's time discipline and the guest's Linux clock
health separately. For hardware PTP, verify NIC timestamping and the actual
`/dev/ptpN` inside the environment where Sonium runs. A bridged virtual NIC
does not establish access to the physical NIC's clock. PCI passthrough gives
the guest control of the passed device and changes its availability to the
host. Document the assignment, driver, clock discipline, and suspend or
migration conditions before comparing results. [Proxmox PCI passthrough](https://github.com/proxmox/pve-docs/blob/master/qm-pci-passthrough.adoc)

## Reproduce the checks

Build the binaries and run the cross-platform deployment smoke. The deployment
smoke uses isolated loopback listeners, a temporary account, and generated audio
data. An unavailable PTP reference tests refusal and explicit fallback. A
physical lab run must establish a healthy LinuxPTP reference independently. The deployment smoke is also wired into the repository's
Linux and macOS CI jobs.

```bash
cargo test --locked --workspace
cargo build --locked --workspace
python3 tests/deployment/clock_smoke.py
```

On a POSIX host with FFmpeg and an available audio device, use the loopback soak
to send two CLI clients paced digital silence. Both clients must report real
callback playout observations and usable probe estimates before capture begins.
The harness records one sample every two seconds and fails on an unexpected
connection or clock-mode change. It keeps authentication files in a temporary
directory. Keep the test host and audio output awake throughout the capture.
On a Mac laptop, leave the lid open for the duration of the test.

```bash
python3 tests/loopback/clock_soak.py --output /tmp/sonium-native-tcp --seconds 600
python3 tests/loopback/clock_soak.py --output /tmp/sonium-fallback-rtp \
  --transport rtp_udp --unavailable-ptp --seconds 600
```

The runner accepts `--device` to select the CPAL output, and `--server-bin`
and `--client-bin` for alternate builds. The generated audio is 48 kHz stereo
silence and the server uses 20 ms chunks and a 1,200 ms buffer. Treat both the
buffer setting and the shared output device as part of this test environment.

With `--unavailable-ptp --exercise-recovery`, the runner pauses one native
client past its probe lease and restarts one client and the server in turn.
It records when fresh sampled playout returns on the expected connections.
These faults affect only the runner's loopback processes.

### Physical audio and recovery

1. Record the binary revision, OS and kernel, NIC/driver, PHC and reference
   identity, network topology, active transport, audio format, device, audio
   buffer, and callback settings. Capture at least 10 minutes per clean
   scenario, then run an overnight trial on hardware selected for deployment.
2. For audio alignment, send identifiable impulses or a timestamped test
   waveform. Capture independent client outputs and a reference from the
   source with one calibrated multichannel interface or equivalent shared
   instrumentation. Calibrate channel delays before the run and use the same
   capture clock for all observations. Report absolute client-to-client
   skew and source-to-output latency separately. For local virtual-device
   measurements, use the [loopback setup](https://github.com/NaturalDevCR/Sonium/tree/main/tests/loopback).
3. Record p50, p95, p99 and maximum alongside sample counts for reference
   alignment, captured audio skew, latency, device drift, network jitter,
   CPU and RSS. Count underruns, presentation deadline misses, and clock
   changes. Define recovery time from fault removal to verified playback
   from the expected generation. Also report the interruption duration.
4. Repeat with an isolated lab impairment affecting the intended direction.
   Test one-way delay and asymmetry, jitter, random loss, and burst loss
   separately from stopping the reference. Record the impairment settings
   and clean up any test queue discipline afterward. [Linux netem](https://man7.org/linux/man-pages/man8/tc-netem.8.html)
5. Record the configured and effective modes, active clock warning, peer
   compatibility, and holdover limit alongside audio measurements. Use
   `chronyc tracking` for a Chrony-managed system clock or LinuxPTP
   observations for the PTP reference. These observations measure the
   reference clock path. [Chrony tracking output](https://chrony-project.org/doc/4.6/chronyc.html) · [LinuxPTP management client](https://www.linuxptp.org/documentation/pmc/)

| Lab fault | Evidence to record |
| --- | --- |
| Time step, suspend/resume, large scheduler gap | Old presentation mapping expires, no stale audio resumes on it, and a fresh mapping precedes playback |
| Lost Sync or management daemon outage | Uncertainty grows during authorized holdover, admissions pause on an unusable clock, and playback stops by the holdover ceiling |
| Grandmaster or UTC mapping change | Old generation retires and incompatible direct peers cannot reuse it |
| Removed PHC or NIC disconnect | The hardware provider loses verification. Any lower-priority mode qualifies against its own prerequisites before use. |
| Server or client restart, media interruption | New session timing and buffers are populated, established peers behave as expected, and recovery duration is recorded |
| Audio device unplug/replug or callback delay | Device and callback telemetry records the interruption, with audio alignment rechecked after recovery |

## Validation record

The [architecture plan](./clock-synchronization-plan.md) describes the status of
the remaining physical qualification work. The measurements below use two
local processes on one output device, so playback percentiles are software
observations. Independent audio channels, LinuxPTP, Wi-Fi, VLAN traversal,
and virtualized PHC access need separate runs.

### macOS native TCP soak

A 600.03-second run used Sonium 0.1.92 debug binaries on macOS 26.6.2
(arm64), FFmpeg-paced PCM silence, 20 ms chunks, and a 1,200 ms buffer.
Two CLI clients opened separate Core Audio streams on the same built-in
48 kHz output. Both clients used native network probes over loopback.
The recorder collected 301 status snapshots and counted 600 new client health
reports. Both sessions stayed connected throughout the run.

**Liveness passed. Playout timing did not stay clean.** The server counted 7,141
client deadline misses. The first burst contributed 419 misses between samples
at 448–454 seconds. The sustained second episode began by 534 seconds and
continued through the end of the capture. Health snapshots showed no
underruns, stale drops, or audio callback xruns. The reference offsets and
reported device cadence remained close to their earlier observations while
both clients' buffers deepened and their software playout timing worsened.
These snapshots do not isolate whether the source cadence, shared output
timing, or their interaction triggered the episodes.

The table uses nearest-rank percentiles from snapshots after the first 30
seconds, with the remaining two-client observations pooled. Group spread is
the difference in reported offsets relative to the same group target.
The playout row describes how the rolling software P95 varied across reports.

| Observed metric | Samples | p50 | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Absolute client clock offset (µs) | 572 | 83 | 481 | 749 | 891 |
| Estimated client clock uncertainty (µs) | 572 | 261 | 459 | 657 | 1,189 |
| Estimated group-offset spread (µs) | 286 | 44 | 100 | 193 | 300 |
| Reported software P95 playout error (ms) | 572 | 5.79 | 265.63 | 281.63 | 281.63 |
| Absolute device cadence drift estimate (ppm) | 568 | 4 | 4 | 5 | 5 |
| Reported network jitter (ms) | 572 | 0 | 0 | 1 | 1 |
| Buffer occupancy (ms) | 572 | 1,140 | 1,380 | 1,420 | 1,420 |
| Server CPU (%) | 286 | 4.5 | 5.8 | 6.5 | 6.9 |
| Server RSS (MiB) | 286 | 20.22 | 44.45 | 44.45 | 44.45 |
| Client CPU per process (%) | 572 | 2.6 | 3.1 | 3.2 | 3.3 |
| Client RSS per process (MiB) | 572 | 21.17 | 24.98 | 25.06 | 25.08 |

Backend output latency was reported as 40 ms throughout the measured window.
Acoustic skew and end-to-end latency were not measured.

### macOS native fallback over RTP/UDP

The server requested software PTP with native authorized as a fallback.
The test provided no PTP service. One client requested native and the other
requested software PTP with native fallback. Both clients ultimately used
native timing against the same server presentation generation. This exercises
capability-aware fallback and probe verification, while live mixed PTP and
native playback still needs a LinuxPTP setup.

| Injected fault | Time to sampled playout |
| --- | ---: |
| One client paused for 6.25 s to expire its native bridge lease | 12.095 s after resuming the process |
| One client stopped and restarted while its peer stayed connected | 2.538 s after the replacement process was launched |
| Server and silence source shut down and restarted | 2.620 s from the shutdown and restart request |

In each case the runner verified a fresh session for the affected clients.
The subsequent 120.01-second run collected 61 status snapshots and 120 new
health reports with two continuously connected RTP/UDP sessions. Its deadline
counter increased by 1,850, with no underruns or callback xruns observed in
the snapshots. After the first 30 seconds, the sampling distribution of the
reported software P95 playout estimate was 14.81 ms at p50, 36.87 ms at p95,
and 57.21 ms at p99 and maximum. This is a transition and liveness check.
Both this run and the native TCP run require further timing qualification
before using them as playback performance baselines.

### Controlled source burst and RIST smoke

A 44.01-second native TCP follow-up replaced FFmpeg with a controlled
producer. It sent 20 ms chunks at the usual rate, injected 15 extra chunks
(300 ms of PCM) in a burst at the 18-second source mark, then returned to
its previous cadence. Both clients stayed connected. The server counted
2,760 presentation deadline misses, beginning with the first sample after
the burst. Observed underruns and callback xruns remained at zero. This
reproduces sustained late software playout when PCM arrives in a burst.
The source of the bursts in the earlier 600-second capture remains
unconfirmed.

Use the same controlled producer with the soak runner:

```bash
python3 tests/loopback/clock_soak.py --output /tmp/sonium-native-burst \
  --seconds 44 --source-burst
```

A 32.01-second replay with the checked-in option produced 1,518 deadline
misses and no reconnects. None of the observed health reports showed
underruns or callback xruns.

A separate 24.01-second smoke with experimental RIST and unavailable-PTP
fallback carried audio to both clients through the full observation window.
There were no reconnects or reported deadline misses after warmup. This trial
used loopback without injected packet loss.

### PCM pacing and callback recovery follow-up

The server now spaces PCM packets by sample duration and paces its reads
through bursts. Chunk timestamps remain on the active server presentation
clock. At the client, the callback discards expired chunks and tails.
The resampler clears its staged audio after a scheduling gap of a processing
block. A source that produces audio faster than real time can still build
up upstream latency.

The A/B retest used two native TCP clients, the same built-in Core Audio
output, a 1,200 ms buffer, and the runner's 300 ms PCM burst. Each capture
lasted 32 seconds. Both clients stayed connected in both runs. The
rolling-P95 maxima below use reports collected after the first 10 seconds.

| Metric | Before | After |
| --- | ---: | ---: |
| Presentation deadline misses | 1,520 | 0 |
| Maximum reported software playout P95 (ms) | 301.72 | 1.52 |


The first 10-minute repeat recorded zero deadline misses and no reconnects
through 402 seconds of usable playback. macOS then logged a clamshell sleep.
After waking, the TCP sessions still exchanged health reports, but Core Audio
had stopped providing sampled playout and the client queues filled. The
runner rejected the capture. A retry with a temporary idle-sleep assertion
opened the built-in audio devices while the lid was closed, but neither client
reported sampled playout during startup. Physical wake recovery remains a
separate verification case.

With the lid open and the Mac kept awake for the duration of the run, two
native TCP clients completed 600.01 seconds on the built-in Core Audio
output. The server counted 600 new health reports and zero presentation
deadline misses. Neither client reconnected. The 301 snapshots showed
zero underruns, stale drops, or callback xruns. Across the 572 client
reports sampled after the first 30 seconds, the reported software
playout P95 was 0.089 ms at the median, 0.117 ms at p95, and 0.159 ms at
p99, with a maximum of 0.605 ms. These are software observations from
a shared output device.


### Phase 8 operating profiles

All six built-in profiles pass configuration tests with their declared
prerequisites. The deployment smoke test applies Multiroom through the admin
preview, reconnects a PCM peer after startup, and stages a second change
with an intentionally occupied UDP port. The failed startup restores the
previous TOML, and the next process resumes native TCP playback.

On December 3, 2026, two Multiroom clients used the 1,000 ms buffer and
20 ms chunks on the same built-in macOS Core Audio output. The 60.01-second
capture included a 300 ms burst of PCM. Across 31 snapshots and 60 new health
reports, there were zero presentation deadline misses, reconnects, underruns,
stale drops, callback starvations, and callback xruns. The maximum reported
rolling software playout P95 was 2.013 ms. Core Audio reported 40 ms device
latency. These observations cover software playout on one shared device.
The preset's physical latency and client-to-client acoustic alignment
still require a calibrated measurement setup.

```bash
python3 tests/loopback/clock_soak.py --output /tmp/sonium-multiroom \
  --seconds 60 --profile multiroom --source-burst
```

A 30-second Resilient run exercised experimental RIST with authorized native
fallback. Both players missed two deadlines when the adaptive tuner reduced
the playback target from 500 to 460 ms. Resilient now defaults to growing
the buffer without shrinking it within a session. The 36.01-second replay
kept the 500 ms target, delivered 36 fresh health reports, and recorded zero
deadline misses, reconnects, underruns, and callback xruns. It used healthy
loopback with no observed sequence gaps. Packet-loss recovery still needs
an impaired network test.

```bash
python3 tests/loopback/clock_soak.py --output /tmp/sonium-resilient \
  --seconds 36 --profile resilient
```

Next, run Balanced with a disciplined Linux system clock, Professional
with a wired software PTP follower, and Real-Time with PHC-capable
Linux NICs. Exercise Resilient over a lossy path and measure acoustic
alignment, recovery, resource use, and long-duration stability across
separate output devices.
