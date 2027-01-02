# Speaker Processing (DSP)

Every client can process the audio for its own loudspeaker: no CamillaDSP, no
virtual sound card. It is off until somebody enables it, and it is independent
of the EQ of a stream, which comes first and applies to all listeners.

```
decode → stream EQ → speaker processing → volume → playout queue
```

The volume comes last so that turning it down does not change what the
compressor and the automatic level do.

## Chain

| Stage | Setting |
|---|---|
| High-pass | `high_pass`: 24 dB/octave, 10–500 Hz |
| Automatic level | `agc` |
| Equalizer | `eq`: up to 20 bands; bells and shelves can react to the level (`dynamic`) |
| Compressor | `multiband`: four bands |
| Stereo image | `stereo`: width and mono bass |
| Preamp | `preamp`: makes room for boosted bands, by itself unless `auto` is off |
| Loudspeaker | `speaker`: Linkwitz-Riley crossover, channel mode, and trim, delay, polarity and mute per output |
| Limiter | `limiter`: true peak, on by default |

`bypass` skips what is a matter of taste. The loudspeaker stage and the limiter
keep working, so a tweeter never gets the bass back.

The processors come from [RustyCast](https://github.com/NaturalDevCR/rustycast)
(MIT) and live in `crates/dsp`.

## In the web UI

Every speaker has a page for its sound, with the curve of the equalizer over the
live spectrum and a meter for every stage. Changes apply while you make them,
and are heard after the buffer.

- **Presets** hold everything except the loudspeaker stage. Five are built in.
- **Import** reads the filters of Room EQ Wizard ("Filter Settings as text") and
  Equalizer APO: peaks, shelves, passes, notches and all-passes, and the preamp.
- **Copy to speakers** keeps the loudspeaker stage of each of them.

## Staying in sync

The chain delays the audio, because the limiter looks ahead: 247 frames at
48 kHz, 5.1 ms. The figure depends on the sample rate only, never on the
settings, and the tests measure that it is the real one.

1. **The client plays earlier.** It schedules processed audio before its time by
   exactly the latency. This alone keeps it in sync with speakers that do not
   process anything.
2. **The client reports.** A `DspReport` tells the server which settings are
   active, their latency, and why an enabled configuration does not work.
3. **The server makes room.** Playing earlier costs the client that much of its
   margin for late packets. The stream therefore adds the highest latency among
   its listeners to its buffer, for all of them at once. It grows immediately
   and shrinks only when the stream is idle.

Measured with two real clients on one sound card clock, pink noise over FLAC:
0.08 ms apart with everything enabled on one of them, and the same without.

### What is not compensated

- **Filters bend the phase around their frequency.** A crossover at 80 Hz delays
  the bass by some 5 ms; the four-band compressor does something similar. That
  is not a delay of the whole signal, so playing earlier cannot undo it. Use the
  same settings on speakers that are heard together.
- **`speaker.channels[].delay_ms`** is deliberate, for example to align a
  subwoofer.
- **Delays after the client**, such as Bluetooth or an AV receiver, are unknown
  to it. Use the client latency for those.

Switching the processing on makes the stream pause for a few milliseconds once.
Changing settings does not. Changes are heard after the buffer, like those of
the stream EQ.

## Formats

Any sample rate, mono or stereo. Mono streams use the settings of the left
output. With more channels the audio passes unprocessed and the client reports
an error.
