# Multi-clock synchronization audit and implementation plan

This audit uses the Sonium checkout at `f294faf` as the pre-change baseline.
Phase 1 establishes the native clock interface and simulated reference-clock
baseline. The clock roadmap is independent of the deployment-hardening and
transport phase numbers used elsewhere in the repository.

## Current synchronization pipeline

| Area | Implementation and assumptions |
| --- | --- |
| Clock acquisition | `crates/sync/src/time_source.rs` defines `TimeSource` and an NTP-like adapter. The live client constructs `TimeProvider` directly in `client/src/controller.rs`. The server reads the OS wall clock using `Timestamp::now()` for chunks and time replies, and `now_us()` for GroupSync. |
| Clock exchange | The client queues a TCP `Time` request, remembers its sequence ID and send time, and matches replies. The server returns its receive time minus the client's send time. The client computes offset as this difference minus half the round trip. Timing includes queue and scheduling delays. UDP sessions also launch native UDP probes on a separate socket and give those observations extra filter weight. |
| Clock estimator | `crates/sync/src/time_provider.rs` estimates offset and drift with a two-state Kalman filter. It applies a fixed 100 ms innovation gate after 20 accepted filter observations and publishes the native offset atomically. Before Phase 1, negative RTT and overflow were unchecked and gated measurements still refreshed the stale timer. The gate cannot distinguish a real time step from sustained measurement bias. |
| Wire timestamps | `crates/protocol/src/header.rs` and `messages/{time,wire_chunk}.rs` use little-endian signed 32-bit seconds and microseconds. Clock values inside the scheduler are signed 64-bit microseconds. The legacy epoch is Unix/POSIX and the wire seconds field reaches its positive limit in 2038. Time replies also reuse the split representation for signed differences. There is no timescale, source identity, or epoch-generation negotiation. |
| Group alignment | `server/src/session.rs` broadcasts GroupSync at 100 ms intervals. `crates/control/src/state.rs` takes the group median of reported whole-millisecond native offsets. After at least 10 filter observations, clients nudge their total scheduling offset toward that target, with a bounded group adjustment. GroupSync's current rate and quality fields do not establish external clock quality. |
| Presentation and buffering | `server/src/streamreader.rs` stamps encoded chunks as they are produced. The client adds stream buffering and configured per-client latency to derive the presentation deadline. Decoded PCM enters `SyncBuffer` or the callback-driven `PlaybackTimeline`; queue age, depth, and jitter influence stale drops and recovery. The server has an optional feedback-based buffer tuner in `session.rs`. |
| Device timing | `client/src/player.rs` uses CPAL to consume PCM on the device clock. The callback path reads an atomic total offset and uses the estimated device output delay when comparing deadlines. It has a timeline mutex, prefill, underrun fade, and format-dependent drift correction: coarse drop/dup plus an occupancy-driven interpolator for f32 output. The legacy path pumps at a 5 ms interval into a ring buffer. Device recovery uses the existing stream restart path. Host-clock offset, output clock drift, and estimated DAC timing are separate quantities. |
| Media transports | TCP remains the default. `crates/transport/src/sender.rs` carries timestamped chunks over TCP or RTP/UDP. RTP has its own wrapping 32-bit 90 kHz clock and wrapping sequence numbers; the Sonium payload retains its timestamp. The experimental `rist` path adds Sonium-native NACK/retransmit and XOR parity in the ARQ sender/receiver. TCP control and Sonium presentation timing are common to the supported transports. |
| Configuration and admin | `crates/common/src/config.rs` provides separate strict server and client schemas. `crates/control/src/config_api.rs` provides authenticated config editing, validation, and reload. `web/src/views/SyncMonitorView.vue` consumes client HealthReport state; the desktop agent starts the same client controller through its Tauri backend. |
| Observability | Version-tolerant `HealthReport` feeds control state, WebSocket events, the Sync Monitor and admin UI, and `server/src/metrics.rs`. Home Assistant consumes the control API and WebSocket updates via `custom_components/sonium`. Existing summaries describe estimated software playout, queue behavior, and offset-to-group, with no calibrated acoustic measurement or external-clock health. |
| Platforms and deployment | Native uses cross-platform Rust time APIs. CPAL device support is platform-specific. The installer and systemd units install/start Sonium, the macOS client has a launchd path, and the desktop agent covers macOS and Windows. Docker/Compose run the server with the mounted configuration. CI exercises Linux and macOS and compiles the Windows workspace. None of these deployment paths establish or validate an external clock for Sonium. |

## Risks at the clock boundary

- Native offset is `server − local`. With unequal one-way delays, the
  estimate includes half the forward/return delay difference. Software
  queuing and packet batching look like path asymmetry. An apparently stable
  estimate can still be biased.
- Legacy playout compares wall-clock readings and server deadlines. A wall
  step can invalidate outstanding probes and queued audio, even when the
  filter correctly rejects a sample. The next provider needs a monotonic
  mapping and explicit discontinuity handling.
- The current GroupSync median compares corrections measured against
  different local clocks. Keep it for native compatibility. A group with
  external providers must coordinate on the presentation timeline, with its
  timing uncertainty tracked separately from its playback corrections.
- Apply the reference-to-local mapping once. Native estimates use the network
  offset once; scheduling applies the group nudge once. An externally mapped
  timestamp must enter playout directly in the negotiated presentation
  domain, without passing through the native offset or treating GroupSync as
  a second reference-clock servo.
- Filter dispersion describes the statistical model. It cannot bound path
  asymmetry, wall-clock steps, oscillator drift during holdover, or device
  playback error.

## Phase 1 design and test sequence

1. Use `crates/sync/src/time_source.rs` to distinguish typed server
   presentation reference readings (signed Unix microseconds), a local
   monotonic observation (`Instant`), and a coherent native diagnostic
   snapshot. Keep a separate lock-free scheduling read with the existing
   combined native and GroupSync translation. Keep provider diagnostics off
   the CPAL path.
2. In `crates/sync/src/time_provider.rs`, pass a monotonic observation into
   the estimator, with production taking it from the local clock and tests
   advancing it explicitly. Keep filter gains, gating threshold, startup
   behavior, and TCP/UDP weighting. Reject invalid RTT arithmetic and keep
   the last accepted probe and estimate coherent under the existing filter
   lock. Keep legacy signed conversions and protect their arithmetic.
3. Use the native source from `client/src/controller.rs` for scheduling and
   reference offset telemetry. Preserve periodic probes, GroupSync behavior,
   buffering, callback atomic handoff, and wire formats. Check UDP interval
   arithmetic before updating the estimator or logging. Validate same-host
   mode and that the GroupSync offset only enters the scheduling read.
4. Run deterministic simulations for symmetric jitter and drift, constant
   path asymmetry, signed offset, outliers, stale/reset behavior, and bad
   timestamps. Record the reference baseline independently of playout. Check
   formatting, compilation, linting, and workspace regressions.

Phase 1 uses existing dependencies. Existing CLI, TOML, and protocol peers
require no migration. Existing Rust implementations of `TimeSource` retain
their scheduling methods and report unknown reference diagnostics by default.
Regression risks include stale-state changes after rejected probes, a changed
meaning for a clock reading, accidentally applying GroupSync twice, and
locking on the callback path.

## Native baseline

Pre-change measurement on macOS arm64 using the debug server from `f294faf`.
A same-host TCP test peer sent a version-2 Hello, then 250 sequential native
Time probes with a 10 ms pause after each reply. Both processes used the same
wall clock, so the expected offset was zero. The test matched replies by ID
and used nearest-rank percentiles. The stream had no active audio source.

| Measurement (µs) | p50 | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: |
| TCP probe RTT | 225 | 524 | 1,491 | 1,618 |
| Absolute raw offset error | 33 | 125 | 343 | 688 |

These figures include local scheduling and queueing. Physical-device
playback alignment, latency, audio drift, CPU/memory use, underruns, and
long-duration recovery require a playback and capture setup.

The Phase 1 deterministic estimator test advances 1,200 observations over
119.9 simulated seconds with 35 ppm of relative drift, a 4 ms RTT, and up to
300 µs of differential path jitter in the offset sample. Absolute offset
error is 1 µs p50, 13 µs p95, 53 µs p99, and 299 µs worst case, including
acquisition. Estimated drift at the end is 34.97 ppm. A separate simulated
8 ms forward / 2 ms return path produces a 3 ms bias with zero true clock
offset. Reproduce with `cargo test --locked -p sonium-sync simulated_ -- --nocapture`.

## Phase 2 system clock implementation plan

- Add a read-only Linux kernel health query to the sync crate using the
  workspace's existing libc version. Track unknown health, loss of discipline,
  maximum error, and rejected wall/monotonic samples. Use injectable samples
  for deterministic tests and report health as unknown on other platforms.
- Add a process-local monotonic projection of Unix microseconds. Publish a
  bounded correction atomically, outside the audio callback. Latch a clock
  discontinuity so that recovery needs a fresh timeline and cleared buffers.
- Add explicit `[sync]` settings to each configuration file. Keep strict
  validation and native defaults. Require verified Linux clock health for
  system mode and keep that startup policy when configurations are reloaded.
- Route server chunk stamps, TCP/UDP time replies, and presentation-related
  announcement timing through the same server clock. Use a backward-compatible,
  versioned ServerSettings marker on the initial settings message. System
  sessions verify alignment with TCP probes and use their own monotonic
  projection for playback. Native peers keep their native translation.
- Test valid/invalid configuration, legacy settings, gradual slew, wall clock
  steps in both directions, unknown/stale kernel health, and peer alignment
  even under asymmetric delay. Run native regressions and document supported
  platforms and recovery behavior.

## Phase 3 software PTP implementation plan

1. Add strict, Linux-only runtime selection for `ptp_software`. Its settings
   identify a single externally managed LinuxPTP follower, the management
   socket, PTP interface, transport and profile. Keep native and OS clock
   configuration compatible with earlier releases.
2. Query the permission-restricted local socket with bounded `pmc` GET
   operations. LinuxPTP exposes port timestamping mode on its read/write
   management socket. Sonium issues fixed read requests to this socket.
   Verify the active port, software timestamping mode, default profile,
   transport, PTP domain, fresh Sync ingress, and UTC time properties.
   Capture grandmaster, offset, and path delay independently from media.
3. Reuse Phase 2's monotonic projection. Authorize a bounded holdover with
   increasing uncertainty for temporary loss of evidence. Only the same
   verified reference may resume on that projection. Retire on incompatible
   clock metadata, clock steps, or holdover expiry.
4. Advertise PTP reference identity in initial server settings. Direct PTP
   clients require matching reference identity and retain Phase 2's TCP
   alignment check. Native peers continue to map Unix presentation timestamps
   with their time exchange.
5. Test report parsing, configuration, health transitions, and wire
   compatibility deterministically. Cross-check Linux builds. Validate
   software timestamps and recovery on deployed Linux Ethernet separately.

## Phase 4 hardware PTP implementation plan

1. Add `ptp_hardware` with automatic interface-associated PHC selection and
   an optional explicit `/dev/ptpN` assertion. Keep the existing TOML defaults
   and require an advertised valid UTC offset for hardware followers.
2. Use Linux timestamping capabilities plus LinuxPTP's live port and PHC
   datasets to verify the requested interface. Open the matching kernel
   character device read-only and close the timeline if the device or
   interface changes.
3. Use Strategy A. Read the PHC with Linux's dynamic clock API to verify the
   PHC against UTC system time and to date hardware Sync ingress. Keep the
   externally disciplined system clock as the presentation reference.
   Include measured PHC-to-system error in the uncertainty budget.
4. Keep PHC I/O and capability queries in the existing clock worker. Support
   bounded holdover for management or PTP evidence loss when the PHC and
   system clock remain healthy. Test negative offsets, device mismatches,
   stale ingress, incompatible timescales and holdover authorization.
5. Defer direct PHC scheduling and specialized cross-timestamping until
   calibrated measurements establish a benefit. Document deployment and a
   physical validation procedure for the verified Strategy A path.

## Phase 5 recovery and mixed-clock implementation plan

- Validate an ordered, opt-in fallback list and a recovery stabilization
  period. Provider readiness remains mode-specific and every new direct-clock
  client verifies server alignment.
- Make server clock changes a new presentation generation. The old
  generation is retired before publication of the next one. Tag server
  broadcast frames and pin each media session to one generation. Reconnect
  clients and refill their buffers. Use fresh UDP SSRCs to reject old media.
- Advertise generation and effective mode in an optional versioned settings
  extension. Keep native Unix timestamps and control framing for older peers.
  The original native-only server policy keeps its GroupSync behavior. A
  native fallback uses its own monotonic Unix projection and clients map
  to it with the native exchange.
- Let clients try explicitly authorized modes on a new connection after
  local clock loss, peer incompatibility, or failed timing validation.
  A recovered direct provider qualifies locally for the stability period
  and must pass peer timing verification on the new connection.
- Report peer timing uncertainty separately from device drift. Cap adaptive
  resampling in ppm, with bounded rate updates and recovery handling isolated
  from reference-clock synchronization. Exercise mixed-clock and failure
  cases with deterministic simulations and TCP loopback where available.

## Phase 6 administration and observability

1. Publish a coherent server snapshot through authenticated `GET /api/status`.
   Record attempted providers, recent fallbacks, and the current recovery step
   from the clock supervisor. Retain PTP observations from the existing
   LinuxPTP worker and keep time-discipline reads out of the control API.
2. Extend client health with optional, versioned timing fields. Measure
   software playout observations, output-device timestamp cadence, and late
   chunks independently, and keep previous binary report layouts readable.
3. Expose numeric telemetry through Prometheus. Keep server reference metrics
   unlabeled and remove per-client timing series using session generations.
4. Add live readouts in the existing admin and Sync Monitor views. Keep
   configuration in the administrator-only TOML editor and apply clock
   changes on restart. Add Home Assistant diagnostic entities with support
   for servers that omit clock status.
5. Verify authentication, the clock lifecycle, legacy report decoding,
   metric cleanup, frontend build, and Home Assistant data models and polling.

## Phase 7 validation

Run the workspace regressions and an isolated deployment smoke. Exercise native
TCP and authorized fallback with real clients using a digital-silence soak.
Keep local software timing and resource observations in the
[clock validation record](./clock-validation.md). Run calibrated audio and
physical LinuxPTP trials separately with the actual NICs, audio devices, and
network topology before publishing deployment performance claims.

## Follow-on phases and migration

Reserve `native`, `system`, `ptp_software`, and `ptp_hardware` for the mode
identifiers. Omitted clock settings continue to select native synchronization
in the server and client schemas. An explicit external mode needs a verified
mapping to the presentation timeline before it becomes active.

| Phase | Modules, dependencies, and validation |
| --- | --- |
| 2. System clock | Implemented the Linux `adjtimex` provider, strict system-mode settings, monotonic scheduling, and in-session peer verification. Validate live discipline and recovery on deployed Linux hosts. Health on Windows and macOS remains unknown. |
| 3. Software PTP | Integrate external software-timestamped LinuxPTP, verify the follower before opening a Unix playback timeline, and track bounded holdover from fresh Sync ingress. Validate behavior on real Ethernet with daemon loss, GM changes, and recovery. |
| 4. Hardware PTP | Implement hardware timestamping and PHC verification using external `ptp4l` and `phc2sys`, with automatic discovery or an explicit device match. Validate real NIC behavior, PHC removal, grandmaster loss, and playback accuracy on a physical Linux deployment. |
| 5. Recovery and mixed groups | Implemented optional presentation generation settings, ordered capability-aware fallback, recovery qualification, mixed reference mapping, controlled rebuffering, per-client uncertainty, and bounded f32 sample-rate correction. Remaining validation includes live mixed PTP and native playback, real clock failover, and long-duration hardware measurements. The signed legacy timestamp range remains in force. |
| 6. Administration and observability | Added authenticated clock status, negotiated client timing telemetry, Prometheus clock and playout metrics, admin and Sync Monitor diagnostics, and Home Assistant entities. Existing roles and legacy report decoding are retained. Long-duration and physical device measurements remain in Phase 7. |
| 7. Deployment validation | See the [validation record](./clock-validation.md) for repeatable deployment checks, local soak results, and the remaining physical test matrix for LinuxPTP, mixed-clock groups, virtualized clocks, and calibrated audio. |
| 8. Operating profiles | Versioned presets, explicit overrides, scoped custom definitions, admin preview, recommendations, and staged startup rollback for clock and listener failures. Physical latency and deployment acceptance remain open. |

### Phase 8 configuration and preview implementation

The server and CLI client resolve versioned TOML profiles through the normal
configuration loaders. Named profiles can inherit a built-in preset and
override scoped values. A stream can select its media settings independently
while sharing the server transport and clock. A group uses its selected stream.

The admin preview reads live clock and playback evidence alongside the stageable
TOML. It can explain recommendations, report prerequisites, and create,
duplicate, rename, import, or export definitions before saving. Admin-staged
changes take effect through a server restart and restore the prior saved
configuration if startup clock or listener checks fail. Real-Time requires
hardware PTP and RTP/UDP on both ends. Runtime health loss uses the existing
generation retirement and rebuffering logic.

The deployment smoke test covers native TCP through Multiroom and a failed
UDP transition with restoration and restart. The remaining physical acceptance
work covers all relevant preset hardware and network scenarios. These include
PHC qualification, audio capture, environmental failures, and sustained
measurements across devices. [Operating profile configuration](../getting-started/configuration.md#operating-profiles)

### Phase 8 preset targets

| Profile | Preferred media | Preferred clock | Preliminary latency target |
| --- | --- | --- | --- |
| Multiroom | TCP | Native | 200–1,000 ms |
| Balanced | TCP | System | 100–300 ms |
| Professional | RTP/UDP | Software PTP | 20–100 ms |
| Real-Time | RTP/UDP | Verified hardware PTP | 2–10 ms |
| Resilient | Experimental Sonium-native RIST | Best healthy compatible provider | 100–500 ms |
| Custom | Administrator-defined | Administrator-defined | Administrator-defined |

Presets coordinate network recovery, buffer and prefill settings, device drift
correction, encoding and packetization, latency, and clock health. Multiroom
uses conservative buffers and recovery across wired and Wi-Fi networks.
Balanced can fall back to native with authorization. Professional validates
software PTP and wired media before reducing buffers. Real-Time requires
verified hardware PTP and calibrated physical audio measurements, with no
silent downgrade. Resilient uses authorized experimental transport and
supported ARQ/FEC, prioritizing continuity. Custom exposes independent tuning
within validated bounds.

Validate interfaces, PHCs, providers, transport, audio devices, platform, and
scheduling capabilities before applying a preset. Report available, available
with warnings, experimental, unsupported, or degraded with reasons. Use the
measured clock, network, device, deadline, and resource telemetry to explain
recommendations. Show configured and effective settings, estimated targets,
measured latency where available, and a preview with disruption warnings.

Support creation, duplication, renaming, import, and export of custom
profiles. Assign profiles at server, stream, group, or client scope where the
setting permits it, and reject conflicting shared stream settings. Stage and
validate coordinated transitions, record outcomes, rebuffer when needed, and
roll back failed changes. Experimentation, privileges, and automatic changes
require explicit authorization. Validate every preset against the Phase 7
measurements and its relevant hardware and network scenarios.

Keep clock monitoring unprivileged where possible. Sonium consumes externally
managed discipline by default. Later PTP management interfaces must validate
inputs, protect privileged operations, and account for unauthenticated timing
sources and rogue grandmasters.
