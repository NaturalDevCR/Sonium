# Virtual Audio Loopback Test

Record two Sonium clients on one host into a shared capture timeline to check
relative timing through their virtual audio paths. Use the same test signal
with simultaneous, calibrated capture of physical outputs to measure playback
alignment across devices. [Clock synchronization and playback](../../docs/src/architecture/sync.md#reference-time-and-playback)

For sustained local software telemetry, run the [clock soak](./clock_soak.py).
It starts its own server and clients, sends digital silence, and writes per-sample
health and process usage. It also has an optional restart and native-probe
expiry sequence. See the [clock validation record](../../docs/src/architecture/clock-validation.md)
for example commands and the distinction between software telemetry and calibrated capture.

## Prerequisites

| Tool | Purpose |
|------|---------|
| **BlackHole** (macOS) or **PulseAudio null-sink** (Linux) | Two virtual audio cables to capture each client's output separately |
| **FFmpeg** | Generate a repeated pulse at the stream's sample rate |
| **Audacity** or another multichannel recorder | Capture both virtual outputs together and measure their relative timing |

The commands assume `sonium-server` and `sonium-client` are on your `PATH`.

### macOS — BlackHole

Install two instances with different channel counts (they register as separate
devices):

```bash
brew install blackhole-2ch blackhole-16ch
```

After installation you should see both devices in *Audio MIDI Setup*.

### Linux — PulseAudio

```bash
pactl load-module module-null-sink sink_name=sonium_a sink_properties=device.description=SoniumA
pactl load-module module-null-sink sink_name=sonium_b sink_properties=device.description=SoniumB
```

## 1 · Start the server

Use a fresh configuration directory for the test server and its administrator
account. Run the following in Bash on a host with the loopback ports free.
FFmpeg generates a 5 ms tone burst once per second at 48 kHz.

```bash
loopback_dir="$(mktemp -d)"
cat > "$loopback_dir/sonium.toml" <<'EOF'
[server]
bind = "127.0.0.1"
control_bind = "127.0.0.1"
mdns = false

[sync]
mode = "native"

[[streams]]
id = "default"
source = "-"
codec = "pcm"
buffer_ms = 1000
chunk_ms = 20
EOF

read -r -s -p "Initial loopback admin password: " SONIUM_INIT_ADMIN_PASSWORD
printf '\n'
if printf '%s' "$SONIUM_INIT_ADMIN_PASSWORD" | sonium-server --config "$loopback_dir/sonium.toml" --init-admin; then
  unset SONIUM_INIT_ADMIN_PASSWORD
  ffmpeg -re -f lavfi -i 'aevalsrc=if(lt(mod(t\,1)\,0.005)\,0.25*sin(2*PI*1000*t)\,0):s=48000' \
    -ac 2 -c:a pcm_s16le -f s16le - | sonium-server --config "$loopback_dir/sonium.toml"
else
  status=$?
  unset SONIUM_INIT_ADMIN_PASSWORD
  exit "$status"
fi
```

## 2 · Start two clients on different virtual devices

```bash
# Terminal 1 — Client A
sonium-client 127.0.0.1 --instance 1 \
    --device "BlackHole 2ch" \
    --name "loopback-A" \
    --log debug

# Terminal 2 — Client B
sonium-client 127.0.0.1 --instance 2 \
    --device "BlackHole 16ch" \
    --name "loopback-B" \
    --log debug
```

Run both commands from an empty working directory so they use the native
default. On Linux, use the device names exposed by your audio backend for
`SoniumA` and `SoniumB`. Check that each client stays audible on its own
monitoring channel.

## 3 · Record both outputs simultaneously

1. Route each virtual output to a separate channel of one multichannel input
   in the recorder. On macOS, an aggregate input device can expose both cables.
2. Allow both clients to finish prefill. Capture both channels in one recording
   from the same capture timeline.
3. Record at least ten pulses for a smoke check. Capture a longer steady run
   when measuring drift or reporting tail percentiles.

## 4 · Measure the offset

Measure the sample difference between corresponding pulses on the two tracks.
Use the same feature for every pulse or use cross-correlation. Divide the
sample difference by the capture sample rate to get seconds. Keep the sign
to show which output leads. For a longer capture, record the number of pulse
pairs and the p50, p95, p99, and worst absolute offset along with the audio
routing and buffer settings. Evaluate the result against the requirements of
the setup.

For hardware validation, connect the physical outputs to a common capture
clock, measure the capture paths' relative delay, and account for it in the
result. Keep clock-reference and software playout telemetry alongside the
audio measurements. [Hardware validation procedure](../../docs/src/architecture/sync.md#hardware-validation-procedure)

## Troubleshooting

- **No sound on a virtual device?**  Make sure the CPAL device name substring
  matches.  Run `sonium-client --log debug` and look for the `"Matched audio
  device"` log line.
- **Audacity shows flat silence?**  Check that the Audacity recording device is
  set to the correct virtual cable, not the built-in microphone.
- **Clicks are offset by exactly one buffer length?**  This suggests the jitter
  buffer or latency offset is misconfigured — try `--latency 0` on both clients.
