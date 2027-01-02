//! User-facing parameters, their limits and the factory presets.

use serde::{Deserialize, Serialize};

/// Enough for what room correction tools such as REW export.
pub const MAX_EQ_BANDS: usize = 20;
pub const COMP_BANDS: usize = 4;
/// Sound travels 17 m in this time.
pub const MAX_CHANNEL_DELAY_MS: f32 = 50.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqKind {
    Bell,
    LowShelf,
    HighShelf,
    Notch,
    LowPass,
    HighPass,
    /// Changes the phase only.
    AllPass,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub enabled: bool,
    pub kind: EqKind,
    pub freq: f32,
    /// Without effect on notches and passes.
    #[serde(default)]
    pub gain_db: f32,
    pub q: f32,
    #[serde(default)]
    pub dynamic: EqDynamics,
}

/// Lets the gain of a band move while the music is loud around its frequency.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqDynamics {
    /// Without effect on notches and passes, which have no gain.
    pub enabled: bool,
    /// How far the gain moves at most. Negative values turn loud parts down.
    pub range_db: f32,
    /// Level around the frequency of the band from which the gain begins to move.
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighPassSettings {
    pub enabled: bool,
    pub freq: f32,
}

/// Slow automatic gain that keeps loudness close to a target.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgcSettings {
    pub enabled: bool,
    pub target_lufs: f32,
    pub max_boost_db: f32,
    pub max_cut_db: f32,
    /// Below this loudness the gain is frozen, so quiet passages are not pumped up.
    pub gate_lufs: f32,
    pub speed_db_per_sec: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    /// At most [`MAX_EQ_BANDS`].
    pub bands: Vec<EqBand>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompBand {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultibandSettings {
    pub enabled: bool,
    pub crossovers: [f32; COMP_BANDS - 1],
    pub bands: [CompBand; COMP_BANDS],
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StereoSettings {
    pub enabled: bool,
    /// 0 is mono, 1 leaves the image untouched, 2 doubles the side signal.
    pub width: f32,
    /// Everything below this frequency becomes mono. Zero turns it off.
    pub mono_below_hz: f32,
}

/// Protects the speaker from peaks. Also works during [`DspSettings::bypass`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimiterSettings {
    pub enabled: bool,
    pub drive_db: f32,
    pub ceiling_dbtp: f32,
    pub release_ms: f32,
}

/// Lowers the level so that boosted bands have room.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreampSettings {
    /// Lower it by the highest gain of the equalizer. Ignores `gain_db`.
    pub auto: bool,
    pub gain_db: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelMode {
    #[default]
    Stereo,
    Mono,
    /// The left channel on both outputs.
    Left,
    Right,
    Swap,
}

/// Linkwitz-Riley filter order: 12, 24 or 48 dB per octave.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrossoverSide {
    pub enabled: bool,
    pub freq: f32,
    pub slope_db_per_oct: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crossover {
    /// For satellites: removes what the subwoofer plays.
    pub high_pass: CrossoverSide,
    /// For subwoofers.
    pub low_pass: CrossoverSide,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputChannel {
    pub trim_db: f32,
    /// Deliberate delay of this output, for example to align a subwoofer. It is not compensated.
    pub delay_ms: f32,
    pub invert: bool,
    pub mute: bool,
}

/// What belongs to the loudspeaker and not to the taste. Also works during bypass, because a
/// tweeter must not get the bass back to compare the sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeakerSettings {
    pub channel_mode: ChannelMode,
    pub crossover: Crossover,
    /// Left and right output.
    pub channels: [OutputChannel; 2],
}

/// Everything is off by default, except a flat equalizer and the limiter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DspSettings {
    /// Compare without effects. The speaker section and the limiter keep working.
    pub bypass: bool,
    pub high_pass: HighPassSettings,
    pub agc: AgcSettings,
    pub eq: EqSettings,
    pub multiband: MultibandSettings,
    pub stereo: StereoSettings,
    pub preamp: PreampSettings,
    pub speaker: SpeakerSettings,
    pub limiter: LimiterSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Neutral,
    Bar,
    Lobby,
    Restaurant,
    Spa,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::Neutral,
        Preset::Bar,
        Preset::Lobby,
        Preset::Restaurant,
        Preset::Spa,
    ];
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{name} must be between {min} and {max}")]
pub struct InvalidSetting {
    pub name: String,
    pub min: f32,
    pub max: f32,
}

impl Default for HighPassSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            freq: 30.0,
        }
    }
}

impl Default for EqBand {
    fn default() -> Self {
        Self {
            enabled: true,
            kind: EqKind::Bell,
            freq: 1_000.0,
            gain_db: 0.0,
            q: 1.0,
            dynamic: EqDynamics::default(),
        }
    }
}

impl Default for PreampSettings {
    fn default() -> Self {
        Self {
            auto: true,
            gain_db: 0.0,
        }
    }
}

impl Default for CrossoverSide {
    fn default() -> Self {
        Self {
            enabled: false,
            freq: 80.0,
            slope_db_per_oct: 24,
        }
    }
}

impl Default for EqDynamics {
    fn default() -> Self {
        Self {
            enabled: false,
            range_db: -6.0,
            threshold_db: -30.0,
            attack_ms: 10.0,
            release_ms: 150.0,
        }
    }
}

impl Default for AgcSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            target_lufs: -16.0,
            max_boost_db: 6.0,
            max_cut_db: 10.0,
            gate_lufs: -40.0,
            speed_db_per_sec: 1.0,
        }
    }
}

impl Default for EqSettings {
    fn default() -> Self {
        const FREQS: [f32; 10] = [
            40.0, 80.0, 160.0, 315.0, 630.0, 1_250.0, 2_500.0, 5_000.0, 10_000.0, 16_000.0,
        ];
        let mut bands = FREQS.map(|freq| EqBand {
            freq,
            ..Default::default()
        });
        bands[0].kind = EqKind::LowShelf;
        bands[0].q = 0.7;
        bands[9].kind = EqKind::HighShelf;
        bands[9].q = 0.7;
        Self {
            enabled: true,
            bands: bands.to_vec(),
        }
    }
}

impl Default for MultibandSettings {
    fn default() -> Self {
        let band = |threshold_db, attack_ms, release_ms| CompBand {
            threshold_db,
            ratio: 2.0,
            attack_ms,
            release_ms,
            makeup_db: 0.0,
        };
        Self {
            enabled: false,
            crossovers: [120.0, 800.0, 5_000.0],
            bands: [
                band(-20.0, 30.0, 250.0),
                band(-22.0, 20.0, 200.0),
                band(-24.0, 10.0, 150.0),
                band(-26.0, 5.0, 100.0),
            ],
        }
    }
}

impl Default for StereoSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            width: 1.0,
            mono_below_hz: 0.0,
        }
    }
}

impl Default for LimiterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            drive_db: 0.0,
            ceiling_dbtp: -1.0,
            release_ms: 120.0,
        }
    }
}

impl DspSettings {
    pub fn preset(preset: Preset) -> Self {
        let mut s = Self::default();
        if preset != Preset::Neutral {
            s.high_pass.enabled = true;
            s.agc.enabled = true;
        }
        let mut eq = |gains: [f32; 10]| {
            for (band, gain) in s.eq.bands.iter_mut().zip(gains) {
                band.gain_db = gain;
            }
        };
        match preset {
            Preset::Neutral => {}
            Preset::Bar => {
                eq([3.0, 2.0, 0.0, -1.5, -1.0, 0.0, 1.0, 1.5, 2.0, 2.0]);
                s.agc.speed_db_per_sec = 1.5;
                s.multiband.enabled = true;
                for (band, (ratio, makeup)) in s.multiband.bands.iter_mut().zip([
                    (3.0, 3.0),
                    (2.5, 2.0),
                    (2.5, 2.5),
                    (2.5, 3.0),
                ]) {
                    band.ratio = ratio;
                    band.makeup_db = makeup;
                }
                s.stereo = StereoSettings {
                    enabled: true,
                    width: 1.1,
                    mono_below_hz: 120.0,
                };
                s.limiter.drive_db = 2.0;
            }
            Preset::Lobby => {
                eq([0.0, -1.0, 0.0, 0.0, 0.0, 0.0, -0.5, 0.0, 1.0, 1.0]);
                s.agc.target_lufs = -18.0;
                s.multiband.enabled = true;
                for band in &mut s.multiband.bands {
                    band.ratio = 1.8;
                    band.makeup_db = 1.0;
                }
            }
            Preset::Restaurant => {
                // Room for conversation: less energy where speech lives.
                eq([0.0, 0.0, -0.5, -1.0, -1.5, -2.5, -2.5, -1.0, 0.5, 1.0]);
                s.agc.target_lufs = -20.0;
                s.multiband.enabled = true;
                for band in &mut s.multiband.bands {
                    band.ratio = 2.0;
                    band.makeup_db = 1.0;
                }
            }
            Preset::Spa => {
                eq([-1.0, 0.0, 0.5, 0.0, 0.0, -0.5, -1.5, -2.0, -1.5, -1.0]);
                s.agc.target_lufs = -23.0;
                s.agc.speed_db_per_sec = 0.5;
                s.stereo = StereoSettings {
                    enabled: true,
                    width: 1.15,
                    mono_below_hz: 0.0,
                };
            }
        }
        s
    }

    pub fn validate(&self) -> Result<(), InvalidSetting> {
        // Written so that NaN is rejected too.
        fn check(
            name: impl Into<String>,
            v: f32,
            min: f32,
            max: f32,
        ) -> Result<(), InvalidSetting> {
            if v >= min && v <= max {
                Ok(())
            } else {
                Err(InvalidSetting {
                    name: name.into(),
                    min,
                    max,
                })
            }
        }
        check("high_pass.freq", self.high_pass.freq, 10.0, 500.0)?;
        check("agc.target_lufs", self.agc.target_lufs, -40.0, -8.0)?;
        check("agc.max_boost_db", self.agc.max_boost_db, 0.0, 24.0)?;
        check("agc.max_cut_db", self.agc.max_cut_db, 0.0, 24.0)?;
        check("agc.gate_lufs", self.agc.gate_lufs, -70.0, -20.0)?;
        check("agc.speed_db_per_sec", self.agc.speed_db_per_sec, 0.1, 12.0)?;
        check(
            "eq.bands count",
            self.eq.bands.len() as f32,
            0.0,
            MAX_EQ_BANDS as f32,
        )?;
        for (i, b) in self.eq.bands.iter().enumerate() {
            check(format!("eq.bands[{i}].freq"), b.freq, 20.0, 20_000.0)?;
            check(format!("eq.bands[{i}].gain_db"), b.gain_db, -24.0, 24.0)?;
            check(format!("eq.bands[{i}].q"), b.q, 0.1, 30.0)?;
            let d = &b.dynamic;
            check(
                format!("eq.bands[{i}].dynamic.range_db"),
                d.range_db,
                -24.0,
                24.0,
            )?;
            check(
                format!("eq.bands[{i}].dynamic.threshold_db"),
                d.threshold_db,
                -80.0,
                0.0,
            )?;
            check(
                format!("eq.bands[{i}].dynamic.attack_ms"),
                d.attack_ms,
                0.5,
                500.0,
            )?;
            check(
                format!("eq.bands[{i}].dynamic.release_ms"),
                d.release_ms,
                10.0,
                3_000.0,
            )?;
        }
        let x = self.multiband.crossovers;
        check("multiband.crossovers[0]", x[0], 40.0, 16_000.0)?;
        // At least a third of an octave apart, so that bands do not collapse.
        check("multiband.crossovers[1]", x[1], x[0] * 1.25, 16_000.0)?;
        check("multiband.crossovers[2]", x[2], x[1] * 1.25, 16_000.0)?;
        for (i, b) in self.multiband.bands.iter().enumerate() {
            check(
                format!("multiband.bands[{i}].threshold_db"),
                b.threshold_db,
                -60.0,
                0.0,
            )?;
            check(format!("multiband.bands[{i}].ratio"), b.ratio, 1.0, 20.0)?;
            check(
                format!("multiband.bands[{i}].attack_ms"),
                b.attack_ms,
                0.5,
                500.0,
            )?;
            check(
                format!("multiband.bands[{i}].release_ms"),
                b.release_ms,
                10.0,
                3_000.0,
            )?;
            check(
                format!("multiband.bands[{i}].makeup_db"),
                b.makeup_db,
                -12.0,
                18.0,
            )?;
        }
        check("stereo.width", self.stereo.width, 0.0, 2.0)?;
        check(
            "stereo.mono_below_hz",
            self.stereo.mono_below_hz,
            0.0,
            500.0,
        )?;
        check("preamp.gain_db", self.preamp.gain_db, -24.0, 12.0)?;
        let crossover = &self.speaker.crossover;
        for (name, side) in [
            ("high_pass", crossover.high_pass),
            ("low_pass", crossover.low_pass),
        ] {
            let name = |field| format!("speaker.crossover.{name}.{field}");
            check(name("freq"), side.freq, 20.0, 20_000.0)?;
            if !matches!(side.slope_db_per_oct, 12 | 24 | 48) {
                return Err(InvalidSetting {
                    name: name("slope_db_per_oct (12, 24 or 48)"),
                    min: 12.0,
                    max: 48.0,
                });
            }
        }
        for (i, c) in self.speaker.channels.iter().enumerate() {
            check(
                format!("speaker.channels[{i}].trim_db"),
                c.trim_db,
                -24.0,
                12.0,
            )?;
            check(
                format!("speaker.channels[{i}].delay_ms"),
                c.delay_ms,
                0.0,
                MAX_CHANNEL_DELAY_MS,
            )?;
        }
        check("limiter.drive_db", self.limiter.drive_db, -12.0, 18.0)?;
        check(
            "limiter.ceiling_dbtp",
            self.limiter.ceiling_dbtp,
            -12.0,
            -0.1,
        )?;
        check("limiter.release_ms", self.limiter.release_ms, 10.0, 2_000.0)
    }
}
