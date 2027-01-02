use crate::db_to_gain;
use crate::loudness::{energy_to_lufs, KWeighting, SILENCE_LUFS};
use crate::settings::AgcSettings;

const CONTROL_FRAMES: usize = 48;
/// Averaging times for the level that steers the gain and for the gate.
const LEVEL_SECS: f64 = 1.5;
const GATE_SECS: f64 = 0.3;

/// Exponential average that is already accurate during its first moments.
#[derive(Clone, Copy, Debug, Default)]
struct Average {
    value: f64,
    weight: f64,
}

impl Average {
    fn add(&mut self, x: f64, k: f64) {
        self.value += k * (x - self.value);
        self.weight += k * (1.0 - self.weight);
    }

    fn get(&self) -> f64 {
        if self.weight > 0.0 {
            self.value / self.weight
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Agc {
    rate: f32,
    settings: AgcSettings,
    weighting: KWeighting,
    level: Average,
    gate: Average,
    gain_db: f32,
    gain: f32,
}

impl Agc {
    pub fn new(rate: f32, s: &AgcSettings) -> Self {
        Self {
            rate,
            settings: *s,
            weighting: KWeighting::new(rate),
            level: Average::default(),
            gate: Average::default(),
            gain_db: 0.0,
            gain: 1.0,
        }
    }

    pub fn set(&mut self, s: &AgcSettings) {
        self.settings = *s;
    }

    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        let dt = CONTROL_FRAMES as f64 / self.rate as f64;
        let (k_level, k_gate) = (
            1.0 - (-dt / LEVEL_SECS).exp(),
            1.0 - (-dt / GATE_SECS).exp(),
        );
        for chunk in audio.chunks_mut(CONTROL_FRAMES * 2) {
            let frames = chunk.len() / 2;
            let energy: f64 = chunk
                .chunks_exact(2)
                .map(|f| self.weighting.energy([f[0], f[1]]))
                .sum::<f64>()
                / frames.max(1) as f64;
            self.gate.add(energy, k_gate);
            let s = &self.settings;
            let now = energy_to_lufs(self.gate.get());
            let open = now > s.gate_lufs;
            if open {
                self.level.add(energy, k_level);
            }

            let wanted = if !s.enabled {
                0.0
            } else if open {
                let level = energy_to_lufs(self.level.get()).max(SILENCE_LUFS);
                (s.target_lufs - level).clamp(-s.max_cut_db, s.max_boost_db)
            } else {
                self.gain_db.clamp(-s.max_cut_db, s.max_boost_db)
            };
            // Turning down is twice as fast as turning up: too loud is worse than too quiet.
            // Turning AGC off should settle in milliseconds even at the slowest speed.
            let up = if s.enabled {
                s.speed_db_per_sec * dt as f32
            } else {
                1.0
            };
            self.gain_db += (wanted - self.gain_db).clamp(-2.0 * up, up);

            let target = db_to_gain(self.gain_db);
            let step = (target - self.gain) / frames.max(1) as f32;
            if self.gain != 1.0 || target != 1.0 {
                for frame in chunk.chunks_exact_mut(2) {
                    self.gain += step;
                    frame[0] *= self.gain;
                    frame[1] *= self.gain;
                }
            }
            self.gain = target;
        }
        self.weighting.flush_denormals();
    }
}
