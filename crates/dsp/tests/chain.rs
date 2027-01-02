#![allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]

use std::f32::consts::PI;

use ebur128::{EbuR128, Mode};
use sonium_dsp::*;

const SAMPLE_RATE_HZ: u32 = 48_000;
const SAMPLE_RATE: f32 = SAMPLE_RATE_HZ as f32;

/// Everything off except the limiter.
fn flat() -> DspSettings {
    let mut s = DspSettings::default();
    s.eq.enabled = false;
    s.preamp.auto = false;
    s
}

fn sine(freq: f32, amp: f32, secs: f32) -> Vec<f32> {
    (0..(secs * SAMPLE_RATE) as usize)
        .flat_map(|i| {
            let x = amp * (2.0 * PI * freq * i as f32 / SAMPLE_RATE).sin();
            [x, x]
        })
        .collect()
}

/// Small deterministic generator, so failures can be reproduced.
fn noise(amp: f32, secs: f32, mut seed: u32) -> Vec<f32> {
    (0..(secs * SAMPLE_RATE) as usize * 2)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            amp * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
        })
        .collect()
}

fn rms_db(audio: &[f32]) -> f32 {
    let mean = audio.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / audio.len() as f64;
    10.0 * mean.log10() as f32
}

/// Gain at one frequency once the chain has settled.
fn gain_at(settings: DspSettings, freq: f32) -> f32 {
    let input = sine(freq, 0.05, 2.0);
    let mut out = input.clone();
    Chain::new(SAMPLE_RATE_HZ, settings).process(&mut out);
    rms_db(&out[SAMPLE_RATE as usize * 2..]) - rms_db(&input[SAMPLE_RATE as usize * 2..])
}

fn true_peak_db(audio: &[f32]) -> f64 {
    let mut meter = EbuR128::new(2, SAMPLE_RATE_HZ, Mode::TRUE_PEAK).unwrap();
    meter.add_frames_f32(audio).unwrap();
    20.0 * meter
        .true_peak(0)
        .unwrap()
        .max(meter.true_peak(1).unwrap())
        .log10()
}

fn assert_close(actual: f32, expected: f32, tolerance: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{what}: {actual} is not {expected} ± {tolerance}"
    );
}

#[test]
fn eq_bands_hit_their_gain() {
    for kind in [EqKind::Bell, EqKind::LowShelf, EqKind::HighShelf] {
        let mut s = flat();
        s.eq.enabled = true;
        s.eq.bands[4] = EqBand {
            enabled: true,
            kind,
            freq: 1_000.0,
            gain_db: 6.0,
            q: 1.0,
            dynamic: EqDynamics::default(),
        };
        let (at, untouched) = match kind {
            EqKind::LowShelf => (40.0, 15_000.0),
            EqKind::HighShelf => (18_000.0, 60.0),
            _ => (1_000.0, 40.0),
        };
        assert_close(gain_at(s.clone(), at), 6.0, 0.2, "boosted");
        assert_close(gain_at(s, untouched), 0.0, 0.2, "untouched");
    }
}

#[test]
fn notch_removes_its_frequency() {
    let mut s = flat();
    s.eq.enabled = true;
    s.eq.bands[0] = EqBand {
        enabled: true,
        kind: EqKind::Notch,
        freq: 60.0,
        gain_db: 0.0,
        q: 5.0,
        dynamic: EqDynamics::default(),
    };
    assert!(gain_at(s.clone(), 60.0) < -30.0);
    assert_close(gain_at(s, 1_000.0), 0.0, 0.1, "far away");
}

#[test]
fn high_pass_cuts_rumble_only() {
    let mut s = flat();
    s.high_pass = HighPassSettings {
        enabled: true,
        freq: 40.0,
    };
    assert_close(gain_at(s.clone(), 40.0), -3.0, 0.3, "corner");
    assert!(gain_at(s.clone(), 20.0) < -22.0);
    assert_close(gain_at(s, 200.0), 0.0, 0.1, "music");
}

#[test]
fn idle_multiband_is_flat() {
    let mut s = flat();
    s.multiband.enabled = true;
    for band in &mut s.multiband.bands {
        band.threshold_db = 0.0;
    }
    for freq in [
        30.0, 90.0, 120.0, 200.0, 500.0, 800.0, 1_500.0, 4_000.0, 5_000.0, 7_000.0, 15_000.0,
    ] {
        assert_close(gain_at(s.clone(), freq), 0.0, 0.2, &format!("{freq} Hz"));
    }
}

#[test]
fn compressor_follows_its_ratio() {
    let mut s = flat();
    s.multiband.enabled = true;
    // Crossovers far away from the tone, so that only one band contributes.
    s.multiband.crossovers = [40.0, 4_000.0, 12_000.0];
    s.multiband.bands[1].threshold_db = -30.0;
    s.multiband.bands[1].ratio = 4.0;
    s.multiband.bands[1].release_ms = 1_000.0;
    let mut audio = sine(400.0, db_to_gain(-10.0), 3.0);
    Chain::new(SAMPLE_RATE_HZ, s).process(&mut audio);
    // 20 dB above the threshold at 4:1 leaves 5 dB, that is a peak of -25 dBFS.
    let level = rms_db(&audio[SAMPLE_RATE as usize * 4..]) + 3.01;
    assert_close(level, -25.0, 0.7, "compressed peak");
}

#[test]
fn limiter_never_exceeds_its_true_peak_ceiling() {
    let mut clicks = vec![0.0f32; SAMPLE_RATE as usize * 2];
    for i in (1_000..clicks.len()).step_by(7_919) {
        clicks[i] = 4.0;
    }
    // A sine at a quarter of the sample rate, 45° off, hides 3 dB between its samples.
    let hidden: Vec<f32> = (0..96_000)
        .flat_map(|i| [1.4 * (PI / 2.0 * i as f32 + PI / 4.0).sin(); 2])
        .collect();
    let signals = [
        ("noise", noise(3.0, 2.0, 7)),
        ("bass", sine(50.0, 2.5, 2.0)),
        ("treble", sine(11_025.0, 2.5, 2.0)),
        ("clicks", clicks),
        ("between samples", hidden),
    ];
    for drive_db in [0.0, 12.0] {
        for (name, signal) in &signals {
            let mut s = flat();
            s.limiter.drive_db = drive_db;
            let mut out = signal.clone();
            Chain::new(SAMPLE_RATE_HZ, s).process(&mut out);
            let peak = true_peak_db(&out);
            assert!(
                peak <= -1.0,
                "{name} at +{drive_db} dB reached {peak:.2} dBTP"
            );
            assert!(
                peak > -4.0,
                "{name} was limited far too much: {peak:.2} dBTP"
            );
        }
    }
}

#[test]
fn quiet_audio_passes_the_limiter_unchanged() {
    let input = noise(0.3, 0.5, 3);
    let mut out = input.clone();
    Chain::new(SAMPLE_RATE_HZ, flat()).process(&mut out);
    let delay = (240 - 1 + 8) * 2;
    for (a, b) in out[delay..].iter().zip(&input) {
        assert!((a - b).abs() < 1e-6);
    }
}

/// Everything off, also the limiter.
fn transparent() -> DspSettings {
    let mut s = flat();
    s.limiter.enabled = false;
    s
}

#[test]
fn nothing_enabled_is_sample_exact_after_the_latency() {
    let mut quiet = transparent();
    // Disabled drive and ceiling must not affect even full-scale transients.
    quiet.limiter.drive_db = 12.0;
    let mut chain = Chain::new(SAMPLE_RATE_HZ, quiet.clone());
    let delay = chain.latency_frames() * 2;
    let mut input = noise(1.0, 0.5, 21);
    input.extend(sine(19_000.0, 1., 0.1));
    let mut out = input.clone();
    out.resize(input.len() + delay, 0.);
    chain.process(&mut out);
    assert_eq!(&out[delay..], input.as_slice());
    assert_eq!(chain.take_meters().limiter_reduction_db, 0.);
    quiet.limiter.enabled = true;
    chain.apply(quiet);
    chain.process(&mut out);
    assert!(chain.take_meters().limiter_reduction_db < -6.);
    chain.apply(transparent());
    let mut switched = input.clone();
    chain.process(&mut switched);
    assert_eq!(&switched[4096 + delay..], &input[4096..input.len() - delay]);
}

/// The player subtracts the declared latency from the playout time, so it has to be true for
/// every setting and sample rate. Filters bend the phase around their frequency, so this looks at
/// the treble, which they leave alone.
#[test]
fn the_declared_latency_is_the_real_one() {
    let mut everything = DspSettings::preset(Preset::Bar);
    for band in &mut everything.eq.bands[..6] {
        band.gain_db = 4.0;
        band.dynamic.enabled = true;
    }
    everything.speaker.crossover.high_pass.enabled = true;
    everything.speaker.channel_mode = ChannelMode::Mono;
    let mut bypassed = everything.clone();
    bypassed.bypass = true;
    let variants = [
        ("transparent", transparent()),
        ("default", DspSettings::default()),
        ("everything", everything),
        ("bypassed", bypassed),
    ];
    for rate in [44_100, 48_000, 96_000, 192_000] {
        for (name, settings) in &variants {
            let mut chain = Chain::new(rate, settings.clone());
            let input: Vec<f32> = noise(0.2, 0.5, 77)
                .chunks_exact(2)
                .flat_map(|f| [f[0], f[0]])
                .collect();
            let mut out = input.clone();
            chain.process(&mut out);
            // Differences of neighbours weaken everything below the treble.
            let bright = |a: &[f32]| -> Vec<f64> {
                let left: Vec<f64> = a.iter().step_by(2).map(|x| *x as f64).collect();
                left.windows(3).map(|w| w[0] - 2.0 * w[1] + w[2]).collect()
            };
            let (before, after) = (bright(&input), bright(&out));
            let likeness = |delay: usize| -> f64 {
                (4_000..14_000).map(|i| after[i] * before[i - delay]).sum()
            };
            let measured = (0..1_200)
                .max_by(|a, b| likeness(*a).total_cmp(&likeness(*b)))
                .unwrap();
            assert_eq!(measured, chain.latency_frames(), "{name} at {rate} Hz");
            let ms = measured as f32 / rate as f32 * 1_000.0;
            assert!((5.0..5.3).contains(&ms), "{ms} ms at {rate} Hz");
        }
    }
}

#[test]
fn bypass_keeps_the_limiter() {
    let mut s = DspSettings::preset(Preset::Bar);
    s.bypass = true;
    let mut out = noise(4.0, 1.0, 11);
    Chain::new(SAMPLE_RATE_HZ, s).process(&mut out);
    assert!(true_peak_db(&out) <= -1.0);
}

#[test]
fn agc_reaches_the_target_from_both_sides() {
    for input_lufs in [-22.0, -8.0] {
        let mut s = flat();
        s.agc.enabled = true;
        // A stereo 1 kHz sine with this amplitude measures almost exactly input_lufs.
        let mut audio = sine(997.0, db_to_gain(input_lufs), 25.0);
        let mut chain = Chain::new(SAMPLE_RATE_HZ, s);
        chain.process(&mut audio);
        assert_close(chain.take_meters().short_term_lufs, -16.0, 0.5, "after AGC");
    }
}

#[test]
fn agc_does_not_lift_background_noise() {
    let mut s = flat();
    s.agc.enabled = true;
    let mut audio = noise(db_to_gain(-55.0), 20.0, 5);
    let mut chain = Chain::new(SAMPLE_RATE_HZ, s);
    chain.process(&mut audio);
    assert_close(chain.take_meters().agc_gain_db, 0.0, 0.01, "gain on noise");
}

#[test]
fn loudness_meter_agrees_with_ebur128() {
    let mut audio = noise(0.2, 4.0, 9);
    audio.iter_mut().skip(1).step_by(2).for_each(|x| *x *= 0.5);
    let mut ours = LoudnessMeter::new(SAMPLE_RATE);
    ours.add(&audio);
    let mut reference = EbuR128::new(2, SAMPLE_RATE_HZ, Mode::S).unwrap();
    reference.add_frames_f32(&audio).unwrap();
    assert_close(
        ours.short_term(),
        reference.loudness_shortterm().unwrap() as f32,
        0.1,
        "short-term",
    );
    assert_close(
        ours.momentary(),
        reference.loudness_momentary().unwrap() as f32,
        0.1,
        "momentary",
    );
}

#[test]
fn mono_bass_and_width() {
    let mut s = flat();
    s.stereo = StereoSettings {
        enabled: true,
        width: 1.0,
        mono_below_hz: 200.0,
    };
    let mut audio = sine(40.0, 0.5, 1.0);
    audio.iter_mut().skip(1).step_by(2).for_each(|x| *x = -*x);
    Chain::new(SAMPLE_RATE_HZ, s.clone()).process(&mut audio);
    assert!(
        rms_db(&audio[SAMPLE_RATE as usize..]) < -30.0,
        "out-of-phase bass must cancel"
    );

    s.stereo = StereoSettings {
        enabled: true,
        width: 0.0,
        mono_below_hz: 0.0,
    };
    let mut audio = noise(0.3, 0.5, 21);
    Chain::new(SAMPLE_RATE_HZ, s).process(&mut audio);
    assert!(
        audio.chunks_exact(2).all(|f| (f[0] - f[1]).abs() < 1e-6),
        "width 0 is mono"
    );
}

#[test]
fn recovers_from_broken_samples() {
    let mut chain = Chain::new(SAMPLE_RATE_HZ, DspSettings::preset(Preset::Bar));
    let mut audio = noise(0.3, 1.0, 13);
    audio[10] = f32::NAN;
    audio[11] = f32::INFINITY;
    audio[501] = f32::NEG_INFINITY;
    audio[900] = f32::MAX;
    chain.process(&mut audio);
    assert!(audio.iter().all(|x| x.is_finite() && x.abs() < 1.0));
    let mut audio = noise(0.3, 1.0, 17);
    chain.process(&mut audio);
    assert!(rms_db(&audio) > -40.0, "audio must come back");
}

#[test]
fn live_changes_do_not_click() {
    let audio = sine(100.0, 0.25, 12.0);
    let mut out = audio.clone();
    let mut chain = Chain::new(SAMPLE_RATE_HZ, flat());
    let mut variants: Vec<DspSettings> = Preset::ALL.map(DspSettings::preset).to_vec();
    variants.push(flat());
    let mut bypassed = DspSettings::preset(Preset::Bar);
    bypassed.bypass = true;
    variants.push(bypassed);
    let mut speaker = flat();
    speaker.speaker.crossover.high_pass = CrossoverSide {
        enabled: true,
        freq: 80.0,
        slope_db_per_oct: 48,
    };
    speaker.speaker.channels[0].trim_db = -3.0;
    variants.push(speaker);
    variants.push(flat());
    let mut few = flat();
    few.eq.enabled = true;
    few.eq.bands.truncate(2);
    few.eq.bands[1].gain_db = 6.0;
    variants.push(few);
    for (i, block) in out.chunks_mut(960 * 2).enumerate() {
        if i % 40 == 20 {
            chain.apply(variants[(i / 40) % variants.len()].clone());
        }
        chain.process(block);
    }
    // The first block contains the abrupt start of the tone itself.
    let left: Vec<f32> = out.iter().step_by(2).skip(960).copied().collect();
    // Second difference: tiny for a 100 Hz sine, large for any discontinuity.
    let bends = left.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs());
    let (at, worst) = bends
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    assert!(
        worst < 0.001,
        "discontinuity of {worst} in block {}, sample {}",
        at / 960,
        at % 960
    );
}

#[test]
fn block_size_does_not_matter() {
    let input = noise(0.5, 1.0, 29);
    let (mut a, mut b) = (input.clone(), input);
    let mut chain = Chain::new(SAMPLE_RATE_HZ, DspSettings::preset(Preset::Lobby));
    chain.process(&mut a);
    let mut chain = Chain::new(SAMPLE_RATE_HZ, DspSettings::preset(Preset::Lobby));
    b.chunks_mut(960 * 2).for_each(|c| chain.process(c));
    let worst = a
        .iter()
        .zip(&b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max);
    assert!(worst < 1e-3, "differs by {worst}");
}

#[test]
fn presets_are_valid_and_survive_json() {
    for preset in Preset::ALL {
        let s = DspSettings::preset(preset);
        s.validate().unwrap();
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<DspSettings>(&json).unwrap(), s);
    }
}

#[test]
fn validation_names_the_problem() {
    let mut s = DspSettings::default();
    s.eq.bands[3].freq = f32::NAN;
    assert_eq!(s.validate().unwrap_err().name, "eq.bands[3].freq");
    let mut s = DspSettings::default();
    s.multiband.crossovers = [1_000.0, 500.0, 5_000.0];
    assert_eq!(s.validate().unwrap_err().name, "multiband.crossovers[1]");
    let mut s = DspSettings::default();
    s.eq.bands = vec![EqBand::default(); MAX_EQ_BANDS + 1];
    assert!(s.validate().is_err());
    let mut s = DspSettings::default();
    s.speaker.channels[1].delay_ms = 60.0;
    assert_eq!(
        s.validate().unwrap_err().name,
        "speaker.channels[1].delay_ms"
    );
    let mut s = DspSettings::default();
    s.speaker.crossover.low_pass.slope_db_per_oct = 18;
    assert!(s.validate().is_err());
}

fn dynamic(range_db: f32, threshold_db: f32) -> DspSettings {
    let mut s = flat();
    s.eq.enabled = true;
    let band = &mut s.eq.bands[5];
    (band.freq, band.q) = (1_000.0, 1.0);
    band.dynamic = EqDynamics {
        enabled: true,
        range_db,
        threshold_db,
        attack_ms: 5.0,
        release_ms: 100.0,
    };
    s
}

/// Change of the level of a tone after everything has settled.
fn change_at(settings: DspSettings, freq: f32, amp: f32) -> f32 {
    let audio = sine(freq, amp, 2.0);
    let mut out = audio.clone();
    Chain::new(SAMPLE_RATE_HZ, settings).process(&mut out);
    let half = audio.len() / 2;
    rms_db(&out[half..]) - rms_db(&audio[half..])
}

#[test]
fn dynamic_bands_only_move_when_it_is_loud() {
    let cut = dynamic(-9.0, -30.0);
    assert_close(
        change_at(cut.clone(), 1_000.0, 0.01),
        0.0,
        0.1,
        "below the threshold",
    );
    assert_close(
        change_at(cut.clone(), 1_000.0, 0.5),
        -8.0,
        1.0,
        "far above the threshold",
    );
    let slightly = change_at(cut.clone(), 1_000.0, 0.05);
    assert!(
        (-4.5..-1.0).contains(&slightly),
        "slightly above: {slightly}"
    );
    // Something loud elsewhere is not the business of this band.
    assert_close(change_at(cut.clone(), 60.0, 0.2), 0.0, 0.2, "a loud bass");
    assert_close(
        change_at(dynamic(6.0, -30.0), 1_000.0, 0.2),
        5.2,
        0.3,
        "upwards",
    );
    // The gain of the band and its movement add up.
    let mut both = cut;
    both.eq.bands[5].gain_db = 4.0;
    assert_close(
        change_at(both.clone(), 1_000.0, 0.01),
        4.0,
        0.1,
        "gain without movement",
    );
    assert_close(
        change_at(both, 1_000.0, 0.4),
        -4.0,
        1.0,
        "gain with movement",
    );
}

#[test]
fn dynamic_bands_show_what_they_do() {
    let mut chain = Chain::new(SAMPLE_RATE_HZ, dynamic(-9.0, -30.0));
    chain.process(&mut sine(1_000.0, 0.5, 1.0));
    let meters = chain.take_meters();
    assert_close(meters.eq_level_db[5], -6.0, 0.5, "level at the band");
    let change = meters.eq_change_db;
    assert_close(change[5], -8.0, 1.0, "the band moves");
    assert!(
        change.iter().enumerate().all(|(i, c)| i == 5 || *c == 0.0),
        "{change:?}"
    );
    // It comes back after its release time.
    chain.process(&mut vec![0.0; 48_000 * 2]);
    assert_close(
        chain.take_meters().eq_change_db[5],
        0.0,
        0.1,
        "after the loud part",
    );
}

#[test]
fn moving_bands_do_not_click() {
    // Second differences of a clean sine stay tiny. A click would stand out.
    let audio = sine(200.0, 0.3, 3.0);
    let mut out = audio.clone();
    let mut s = dynamic(-12.0, -40.0);
    s.eq.bands[5].freq = 200.0;
    let mut chain = Chain::new(SAMPLE_RATE_HZ, s.clone());
    let kinds = [
        EqKind::Bell,
        EqKind::LowShelf,
        EqKind::HighShelf,
        EqKind::Notch,
    ];
    for (i, block) in out.chunks_mut(960 * 2).enumerate() {
        if i % 7 == 6 {
            let band = &mut s.eq.bands[5];
            band.freq = if i % 2 == 0 { 200.0 } else { 700.0 };
            band.gain_db = (i % 5) as f32 * 3.0 - 6.0;
            band.kind = kinds[i / 7 % 4];
            band.dynamic.enabled = i % 3 != 0;
            chain.apply(s.clone());
        }
        chain.process(block);
    }
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let worst = left
        .windows(3)
        .skip(4_800)
        .map(|w| (w[0] - 2.0 * w[1] + w[2]).abs())
        .fold(0.0, f32::max);
    // The sine itself, with all the gain that is possible here, reaches 0.0005.
    assert!(worst < 0.0015, "{worst}");
}

#[test]
fn spectrum_shows_tones_at_their_level() {
    let at = |freq: f32| ((freq / 20.0).ln() / 1000f32.ln() * (SPECTRUM_BANDS - 1) as f32).round();
    for freq in [40.0, 100.0, 1_000.0, 8_000.0] {
        let mut chain = Chain::new(SAMPLE_RATE_HZ, flat());
        assert_eq!(chain.spectrum(), None);
        chain.analyze(true);
        chain.process(&mut sine(freq, 0.1, 1.0));
        let spectrum = chain.spectrum().unwrap();
        assert_eq!(spectrum.input.len(), SPECTRUM_BANDS);
        let (peak, level) = spectrum
            .input
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        assert!(
            (peak as f32 - at(freq)).abs() <= 3.0,
            "{freq} Hz is at point {peak}"
        );
        assert_close(*level, -20.0, 1.0, "level of the tone");
        assert_close(spectrum.output[peak], *level, 0.2, "nothing changes it");
    }
    // Before and after the equalizer
    let mut s = flat();
    s.eq.enabled = true;
    (s.eq.bands[5].freq, s.eq.bands[5].gain_db) = (1_000.0, -12.0);
    let mut chain = Chain::new(SAMPLE_RATE_HZ, s);
    chain.analyze(true);
    chain.process(&mut sine(1_000.0, 0.1, 1.0));
    let spectrum = chain.spectrum().unwrap();
    let i = at(1_000.0) as usize;
    assert_close(
        spectrum.output[i] - spectrum.input[i],
        -12.0,
        0.2,
        "the equalizer",
    );
}

#[test]
fn short_settings_are_filled_in() {
    let s: DspSettings = serde_json::from_str(
        r#"{"eq":{"bands":[{"enabled":true,"kind":"low_pass","freq":80,"q":0.7}]}}"#,
    )
    .unwrap();
    s.validate().unwrap();
    assert_eq!(s.eq.bands.len(), 1);
    assert!(s.eq.enabled && s.limiter.enabled && !s.agc.enabled);
    assert!(!s.eq.bands[0].dynamic.enabled);
}

#[test]
fn passes_of_the_equalizer() {
    let mut s = flat();
    s.eq.enabled = true;
    let pass = |kind| EqBand {
        kind,
        freq: 1_000.0,
        q: 0.707,
        ..Default::default()
    };
    s.eq.bands = vec![pass(EqKind::LowPass)];
    assert_close(gain_at(s.clone(), 1_000.0), -3.0, 0.1, "corner");
    assert!(gain_at(s.clone(), 8_000.0) < -35.0);
    s.eq.bands = vec![pass(EqKind::HighPass)];
    assert!(gain_at(s.clone(), 125.0) < -35.0);
    s.eq.bands = vec![pass(EqKind::AllPass)];
    assert_close(gain_at(s, 1_000.0), 0.0, 0.01, "all-pass");
}

fn split(freq: f32, slope: u8) -> (DspSettings, DspSettings) {
    let side = CrossoverSide {
        enabled: true,
        freq,
        slope_db_per_oct: slope,
    };
    let (mut low, mut high) = (flat(), flat());
    low.speaker.crossover.low_pass = side;
    high.speaker.crossover.high_pass = side;
    (low, high)
}

#[test]
fn crossover_slopes() {
    for slope in [12, 24, 48] {
        let (low, high) = split(200.0, slope);
        // Linkwitz-Riley: 1 / (1 + (f / fc)^n)
        let octave_away = -20.0 * (1.0 + 2f32.powi(slope as i32 / 6)).log10();
        for (settings, far) in [(low, 400.0), (high, 100.0)] {
            assert_close(gain_at(settings.clone(), 200.0), -6.0, 0.1, "corner");
            assert_close(gain_at(settings, far), octave_away, 0.2, "one octave");
        }
    }
}

/// Two Sonium speakers, one of them the subwoofer, have to sound like one.
#[test]
fn a_subwoofer_and_a_satellite_add_up() {
    for slope in [24, 48] {
        let (low, high) = split(80.0, slope);
        for freq in [30.0, 60.0, 80.0, 100.0, 200.0, 2_000.0] {
            let input = sine(freq, 0.05, 2.0);
            let (mut a, mut b) = (input.clone(), input.clone());
            Chain::new(SAMPLE_RATE_HZ, low.clone()).process(&mut a);
            Chain::new(SAMPLE_RATE_HZ, high.clone()).process(&mut b);
            let sum: Vec<f32> = a.iter().zip(&b).map(|(a, b)| a + b).collect();
            let half = input.len() / 2;
            let gain = rms_db(&sum[half..]) - rms_db(&input[half..]);
            assert_close(gain, 0.0, 0.1, &format!("{freq} Hz at {slope} dB/oct"));
        }
    }
}

#[test]
fn channels_are_routed_trimmed_and_inverted() {
    let run = |mode, change: fn(&mut [OutputChannel; 2])| {
        let mut s = transparent();
        s.speaker.channel_mode = mode;
        change(&mut s.speaker.channels);
        let mut audio = [0.5, 0.1].repeat(2_000);
        Chain::new(SAMPLE_RATE_HZ, s).process(&mut audio);
        [audio[3_998], audio[3_999]].map(|x| (x * 1_000.0).round() / 1_000.0)
    };
    assert_eq!(run(ChannelMode::Stereo, |_| ()), [0.5, 0.1]);
    assert_eq!(run(ChannelMode::Mono, |_| ()), [0.3, 0.3]);
    assert_eq!(run(ChannelMode::Left, |_| ()), [0.5, 0.5]);
    assert_eq!(run(ChannelMode::Right, |_| ()), [0.1, 0.1]);
    assert_eq!(run(ChannelMode::Swap, |_| ()), [0.1, 0.5]);
    let changed = run(ChannelMode::Stereo, |c| {
        c[0].trim_db = -6.0;
        c[0].invert = true;
        c[1].mute = true;
    });
    assert_eq!(changed, [-0.251, 0.0]);
}

#[test]
fn one_channel_can_play_later_than_the_other() {
    let mut s = transparent();
    s.speaker.channels[1].delay_ms = 10.0;
    let mut chain = Chain::new(SAMPLE_RATE_HZ, s);
    let mut audio = vec![0.0; 4_000];
    (audio[0], audio[1]) = (0.5, 0.5);
    chain.process(&mut audio);
    let latency = chain.latency_frames();
    let at = |ch: usize| audio.iter().skip(ch).step_by(2).position(|x| *x == 0.5);
    assert_eq!(at(0), Some(latency), "the other channel keeps its time");
    assert_eq!(at(1), Some(latency + 480));
}

/// A tweeter must not get the bass back while somebody compares the sound.
#[test]
fn bypass_keeps_the_crossover() {
    let (_, mut high) = split(2_000.0, 24);
    high.eq.enabled = true;
    high.eq.bands[7].gain_db = -12.0;
    let eq_at = high.eq.bands[7].freq;
    assert!(gain_at(high.clone(), eq_at) < -10.0);
    high.bypass = true;
    assert_close(gain_at(high.clone(), eq_at), 0.0, 0.3, "no equalizer");
    assert!(gain_at(high, 200.0) < -50.0, "still no bass");
}

#[test]
fn automatic_preamp_makes_room_for_the_equalizer() {
    let mut s = flat();
    s.eq.enabled = true;
    s.preamp.auto = true;
    assert_eq!(preamp_db(SAMPLE_RATE, &s), 0.0);
    s.eq.bands[5].gain_db = 6.0;
    s.eq.bands[6].gain_db = -3.0;
    let gain = preamp_db(SAMPLE_RATE, &s);
    assert!((-6.0..-5.0).contains(&gain), "{gain}");
    assert_close(gain_at(s.clone(), 1_250.0), 0.0, 0.3, "loudest frequency");
    s.eq.bands[5].enabled = false;
    assert_close(preamp_db(SAMPLE_RATE, &s), 0.0, 0.01, "cuts need no room");
    s.preamp.auto = false;
    s.preamp.gain_db = -4.0;
    assert_eq!(preamp_db(SAMPLE_RATE, &s), -4.0);
}

#[test]
fn live_analyzers_measure_independent_stages_and_stereo_phase() {
    let peak = |v: &[f32]| v.iter().copied().fold(-100.0, f32::max);
    let mut settings = flat();
    settings.agc.enabled = true;
    settings.agc.speed_db_per_sec = 12.0;
    settings.agc.target_lufs = -14.0;
    settings.eq.enabled = true;
    (settings.eq.bands[5].freq, settings.eq.bands[5].gain_db) = (1000., -6.);
    settings.multiband.enabled = true;
    for band in &mut settings.multiband.bands {
        band.ratio = 1.0;
        band.makeup_db = 3.0;
    }
    settings.limiter.drive_db = 4.;
    let mut chain = Chain::new(SAMPLE_RATE_HZ, settings);
    chain.analyze(true);
    let mut signal = sine(1000., 0.05, 2.);
    let mut reference = signal.clone();
    Chain::new(SAMPLE_RATE_HZ, chain.settings().clone()).process(&mut reference);
    chain.process(&mut signal);
    assert_eq!(signal, reference);
    let s = chain.spectrum().unwrap();
    assert_close(peak(&s.agc_input), -26., 0.3, "before automatic gain");
    assert!(peak(&s.input) > peak(&s.agc_input) + 2.);
    assert_close(peak(&s.eq_output) - peak(&s.input), -6., 0.3, "after EQ");
    assert_close(
        peak(&s.multiband_output) - peak(&s.eq_output),
        3.,
        0.3,
        "compressor makeup",
    );
    assert_close(
        peak(&s.output) - peak(&s.limiter_input),
        4.,
        0.3,
        "limiter drive",
    );
    assert_close(s.correlation.unwrap(), 1., 0.001, "mono");
    assert_close(peak(&s.mid), peak(&s.limiter_input), 0.1, "mid");
    assert!(peak(&s.side) < -90.);
    let mut anti = sine(500., 0.1, 1.);
    for pair in anti.chunks_exact_mut(2) {
        pair[1] = -pair[0];
    }
    let mut chain = Chain::new(SAMPLE_RATE_HZ, flat());
    chain.analyze(true);
    assert_eq!(chain.spectrum().unwrap().correlation, None);
    chain.process(&mut anti);
    let s = chain.spectrum().unwrap();
    assert_close(s.correlation.unwrap(), -1., 0.001, "inverted channel");
    assert_close(peak(&s.side), -20., 0.3, "side");
    assert!(peak(&s.mid) < -90.);
    chain.analyze(false);
    assert!(chain.spectrum().is_none());
}
