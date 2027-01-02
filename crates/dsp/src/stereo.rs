use crate::biquad::{Biquad, Coeffs, Q_BUTTERWORTH};
use crate::settings::StereoSettings;
use crate::Ramp;

/// Mid/side width control with optional mono bass.
#[derive(Clone, Debug)]
pub(crate) struct Stereo {
    rate: f32,
    width: Ramp,
    /// Removing low frequencies from the side signal makes the bass mono.
    side_filter: Biquad,
    mono_bass: Ramp,
}

/// Lower values are inaudible and count as off.
const LOWEST_HZ: f32 = 20.0;

fn side_filter(rate: f32, s: &StereoSettings) -> Coeffs {
    Coeffs::high_pass(rate, s.mono_below_hz.max(LOWEST_HZ) as f64, Q_BUTTERWORTH)
}

fn mono_bass(s: &StereoSettings) -> f32 {
    if s.enabled && s.mono_below_hz >= LOWEST_HZ {
        1.0
    } else {
        0.0
    }
}

fn width(s: &StereoSettings) -> f32 {
    if s.enabled {
        s.width
    } else {
        1.0
    }
}

impl Stereo {
    pub fn new(rate: f32, s: &StereoSettings) -> Self {
        Self {
            rate,
            width: Ramp::new(width(s)),
            side_filter: Biquad::new(side_filter(rate, s)),
            mono_bass: Ramp::new(mono_bass(s)),
        }
    }

    pub fn set(&mut self, s: &StereoSettings) {
        self.width.set(width(s));
        self.mono_bass.set(mono_bass(s));
        // While fading out, keep the filter where it is.
        if mono_bass(s) > 0.0 {
            self.side_filter.set(side_filter(self.rate, s));
        }
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        let filter_off = self.mono_bass.is_settled_at(0.0);
        if filter_off {
            self.side_filter.reset();
            if self.width.is_settled_at(1.0) {
                return;
            }
        }
        for frame in audio.chunks_exact_mut(2) {
            let mid = 0.5 * (frame[0] + frame[1]);
            let mut side = 0.5 * (frame[0] - frame[1]) * self.width.next();
            if !filter_off {
                let filtered = self.side_filter.tick([side, 0.0])[0];
                side += self.mono_bass.next() * (filtered - side);
            }
            frame[0] = mid + side;
            frame[1] = mid - side;
        }
        self.side_filter.flush_denormals();
    }
}
