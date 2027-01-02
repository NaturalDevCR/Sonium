//! Channel routing, crossover, trim, polarity and delay of a loudspeaker.

use std::f64::consts::FRAC_1_SQRT_2;

use crate::biquad::{Biquad, Coeffs};
use crate::settings::{ChannelMode, CrossoverSide, SpeakerSettings, MAX_CHANNEL_DELAY_MS};
use crate::{db_to_gain, Ramp, RAMP_SAMPLES};

const SECTIONS: usize = 4;

/// Linkwitz-Riley filters are two equal Butterworth filters in a row, so that the two sides of a
/// crossover add up to a flat response.
#[derive(Clone, Debug)]
struct Side {
    sections: [Biquad; SECTIONS],
}

fn sections(rate: f32, s: &CrossoverSide, high: bool) -> [Coeffs; SECTIONS] {
    const BW4: [f64; 2] = [0.541_196_1, 1.306_563];
    let q: &[f64] = match s.slope_db_per_oct {
        _ if !s.enabled => &[],
        12 => &[0.5],
        24 => &[FRAC_1_SQRT_2, FRAC_1_SQRT_2],
        _ => &[BW4[0], BW4[1], BW4[0], BW4[1]],
    };
    let freq = s.freq as f64;
    std::array::from_fn(|i| match q.get(i) {
        Some(q) if high => Coeffs::high_pass(rate, freq, *q),
        Some(q) => Coeffs::low_pass(rate, freq, *q),
        // Passes everything, but leaves a real filter without a jump.
        None => Coeffs::bell(rate, freq, FRAC_1_SQRT_2, 0.0),
    })
}

impl Side {
    fn new(rate: f32, s: &CrossoverSide, high: bool) -> Self {
        Self {
            sections: sections(rate, s, high).map(Biquad::new),
        }
    }

    fn set(&mut self, rate: f32, s: &CrossoverSide, high: bool) {
        for (filter, coeffs) in self.sections.iter_mut().zip(sections(rate, s, high)) {
            filter.set(coeffs);
        }
    }
}

/// A delay whose length changes by fading over to the new one.
#[derive(Clone, Debug)]
struct Delay {
    ring: Vec<f32>,
    at: usize,
    from: usize,
    to: usize,
    fade: u32,
}

impl Delay {
    fn new(rate: f32, frames: usize) -> Self {
        Self {
            ring: vec![0.0; (rate * MAX_CHANNEL_DELAY_MS * 0.001) as usize + 2],
            at: 0,
            from: frames,
            to: frames,
            fade: 0,
        }
    }

    #[inline]
    fn tick(&mut self, x: f32, wanted: usize) -> f32 {
        let size = self.ring.len();
        self.ring[self.at] = x;
        let tap = |frames: usize| self.ring[(self.at + size - frames) % size];
        if self.fade == 0 && wanted != self.to {
            (self.from, self.to, self.fade) = (self.to, wanted, RAMP_SAMPLES);
        }
        let y = if self.fade > 0 {
            self.fade -= 1;
            let old = self.fade as f32 / RAMP_SAMPLES as f32;
            tap(self.from) * old + tap(self.to) * (1.0 - old)
        } else {
            tap(self.to)
        };
        self.at = (self.at + 1) % size;
        y
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Speaker {
    rate: f32,
    high_pass: Side,
    low_pass: Side,
    /// `gains[out][in]`
    gains: [[Ramp; 2]; 2],
    delays: [Delay; 2],
    delay_frames: [usize; 2],
}

fn matrix(s: &SpeakerSettings, preamp_db: f32) -> [[f32; 2]; 2] {
    let routes = match s.channel_mode {
        ChannelMode::Stereo => [[1.0, 0.0], [0.0, 1.0]],
        ChannelMode::Mono => [[0.5, 0.5], [0.5, 0.5]],
        ChannelMode::Left => [[1.0, 0.0], [1.0, 0.0]],
        ChannelMode::Right => [[0.0, 1.0], [0.0, 1.0]],
        ChannelMode::Swap => [[0.0, 1.0], [1.0, 0.0]],
    };
    std::array::from_fn(|out| {
        let c = &s.channels[out];
        let gain = match (c.mute, c.invert) {
            (true, _) => 0.0,
            (_, true) => -db_to_gain(c.trim_db + preamp_db),
            _ => db_to_gain(c.trim_db + preamp_db),
        };
        routes[out].map(|x| x * gain)
    })
}

fn delay_frames(rate: f32, s: &SpeakerSettings) -> [usize; 2] {
    s.channels
        .map(|c| (c.delay_ms * 0.001 * rate).round() as usize)
}

impl Speaker {
    pub fn new(rate: f32, s: &SpeakerSettings, preamp_db: f32) -> Self {
        let delay_frames = delay_frames(rate, s);
        Self {
            rate,
            high_pass: Side::new(rate, &s.crossover.high_pass, true),
            low_pass: Side::new(rate, &s.crossover.low_pass, false),
            gains: matrix(s, preamp_db).map(|row| row.map(Ramp::new)),
            delays: delay_frames.map(|frames| Delay::new(rate, frames)),
            delay_frames,
        }
    }

    pub fn set(&mut self, s: &SpeakerSettings, preamp_db: f32) {
        self.high_pass.set(self.rate, &s.crossover.high_pass, true);
        self.low_pass.set(self.rate, &s.crossover.low_pass, false);
        for (row, targets) in self.gains.iter_mut().zip(matrix(s, preamp_db)) {
            for (gain, target) in row.iter_mut().zip(targets) {
                gain.set(target);
            }
        }
        self.delay_frames = delay_frames(self.rate, s);
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        let sides = [&mut self.high_pass, &mut self.low_pass];
        for section in sides.into_iter().flat_map(|side| &mut side.sections) {
            section.process(audio);
        }
        for frame in audio.chunks_exact_mut(2) {
            let input = [frame[0], frame[1]];
            for out in 0..2 {
                let [a, b] = &mut self.gains[out];
                let x = input[0] * a.next() + input[1] * b.next();
                frame[out] = self.delays[out].tick(x, self.delay_frames[out]);
            }
        }
    }
}
