//! The equalizer that shapes the signal before the denoising model hears it.

use crate::ramp::Ramp;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

/// Largest boost or cut of one band.
pub const EQ_LIMIT_DB: f32 = 12.0;
const STEP_DB: f32 = 0.5;
const LOW_CUT_HZ: f64 = 80.0;

#[derive(Clone, Copy)]
enum Shape {
    LowShelf,
    Peak,
    HighShelf,
}

/// Center frequency in Hz and short label of each band.
pub const EQ_BANDS: [(f32, &str); 6] = [
    (100.0, "100"),
    (250.0, "250"),
    (700.0, "700"),
    (1_800.0, "1.8K"),
    (4_000.0, "4K"),
    (9_000.0, "9K"),
];
const BANDS: usize = EQ_BANDS.len();

#[derive(Clone, Debug, PartialEq)]
pub struct EqSettings {
    pub enabled: bool,
    /// Removes rumble below 80 Hz.
    pub low_cut: bool,
    gains: [f32; BANDS],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            low_cut: false,
            gains: [0.0; BANDS],
        }
    }
}

impl EqSettings {
    pub fn gain_db(&self, band: usize) -> f32 {
        self.gains[band]
    }

    pub fn fraction(&self, band: usize) -> f32 {
        self.gains[band] / (2.0 * EQ_LIMIT_DB) + 0.5
    }

    /// Sets a band from a fraction of its range, where one half is flat.
    pub fn set_fraction(&mut self, band: usize, fraction: f32) {
        if band < BANDS && !fraction.is_nan() {
            let db = (fraction.clamp(0.0, 1.0) - 0.5) * 2.0 * EQ_LIMIT_DB;
            self.gains[band] = (db / STEP_DB).round() * STEP_DB;
        }
    }

    pub fn is_flat(&self) -> bool {
        !self.low_cut && self.gains.iter().all(|&g| g == 0.0)
    }

    /// Total gain in dB at a frequency, as heard at the given sample rate.
    pub fn response_db(&self, hz: f32, rate: u32) -> f32 {
        let w = TAU * hz as f64 / rate as f64;
        let gain: f64 = self
            .sections(rate)
            .iter()
            .flatten()
            .map(|s| s.magnitude(w))
            .product();
        20.0 * gain.max(1e-6).log10() as f32
    }

    /// Bands that do nothing are `None`, so a flat equalizer is bit-exact.
    fn sections(&self, rate: u32) -> [Option<Coefficients>; BANDS + 1] {
        let mut sections = [None; BANDS + 1];
        if !self.enabled {
            return sections;
        }
        for (i, (section, &gain)) in sections.iter_mut().zip(&self.gains).enumerate() {
            let shape = match i {
                0 => Shape::LowShelf,
                i if i == BANDS - 1 => Shape::HighShelf,
                _ => Shape::Peak,
            };
            *section = (gain != 0.0)
                .then(|| Coefficients::band(shape, EQ_BANDS[i].0 as f64, gain as f64, rate));
        }
        sections[BANDS] = self.low_cut.then(|| Coefficients::low_cut(rate));
        sections
    }
}

/// A biquad normalized so that `a0` is one. Formulas from the RBJ audio EQ cookbook.
#[derive(Clone, Copy)]
struct Coefficients {
    b: [f64; 3],
    a: [f64; 2],
}

impl Coefficients {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: b.map(|v| v / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
        }
    }

    /// Angular frequency, kept below Nyquist for files with a low sample rate.
    fn omega(hz: f64, rate: u32) -> f64 {
        TAU * (hz / rate as f64).min(0.45)
    }

    fn band(shape: Shape, hz: f64, db: f64, rate: u32) -> Self {
        let a = 10f64.powf(db / 40.0);
        let (sin, cos) = Self::omega(hz, rate).sin_cos();
        let q = match shape {
            Shape::Peak => 1.0,
            _ => FRAC_1_SQRT_2,
        };
        let alpha = sin / (2.0 * q);
        // The high shelf is the low shelf mirrored around the center frequency.
        let shelf = |c: f64, m: f64| {
            let r = 2.0 * a.sqrt() * alpha;
            Self::new(
                [
                    a * ((a + 1.0) - (a - 1.0) * c + r),
                    m * 2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                    a * ((a + 1.0) - (a - 1.0) * c - r),
                ],
                [
                    (a + 1.0) + (a - 1.0) * c + r,
                    m * -2.0 * ((a - 1.0) + (a + 1.0) * c),
                    (a + 1.0) + (a - 1.0) * c - r,
                ],
            )
        };
        match shape {
            Shape::LowShelf => shelf(cos, 1.0),
            Shape::HighShelf => shelf(-cos, -1.0),
            Shape::Peak => Self::new(
                [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
                [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
            ),
        }
    }

    fn low_cut(rate: u32) -> Self {
        let (sin, cos) = Self::omega(LOW_CUT_HZ, rate).sin_cos();
        let alpha = sin * FRAC_1_SQRT_2;
        let b = (1.0 + cos) / 2.0;
        Self::new([b, -2.0 * b, b], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    }

    fn magnitude(&self, w: f64) -> f64 {
        let at = |c0: f64, c1: f64, c2: f64| {
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re.hypot(im)
        };
        at(self.b[0], self.b[1], self.b[2]) / at(1.0, self.a[0], self.a[1])
    }
}

/// Filters one channel. Settings can change while it runs.
pub struct Equalizer {
    rate: u32,
    sections: [Option<Coefficients>; BANDS + 1],
    memory: [[f64; 2]; BANDS + 1],
    wet: [Ramp; BANDS + 1],
}

impl Equalizer {
    pub fn new(settings: &EqSettings, rate: u32) -> Self {
        let sections = settings.sections(rate);
        Self {
            rate,
            sections,
            wet: sections.map(|c| Ramp::new(if c.is_some() { 1.0 } else { 0.0 })),
            memory: Default::default(),
        }
    }

    pub fn update(&mut self, settings: &EqSettings) {
        for (i, next) in settings.sections(self.rate).into_iter().enumerate() {
            // Retain the delay elements across coefficient changes. On bypass
            // keep filtering until the dry signal has fully faded in.
            if next.is_some() {
                self.sections[i] = next;
            }
            self.wet[i].set(if next.is_some() { 1.0 } else { 0.0 }, self.rate);
        }
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        for (i, section) in self.sections.iter_mut().enumerate() {
            let Some(c) = *section else { continue };
            let m = &mut self.memory[i];
            for s in samples.iter_mut() {
                let wet = self.wet[i].next();
                if wet == 0.0 {
                    *section = None;
                    *m = [0.0; 2];
                    break;
                }
                let x = *s as f64;
                let y = c.b[0] * x + m[0];
                m[0] = c.b[1] * x - c.a[0] * y + m[1];
                m[1] = c.b[2] * x - c.a[1] * y;
                // Stop an inaudible decay before it produces subnormal samples.
                if m[0].abs() < f32::MIN_POSITIVE as f64 && m[1].abs() < f32::MIN_POSITIVE as f64 {
                    *m = [0.0; 2];
                }
                *s = if wet == 1.0 {
                    y as f32
                } else {
                    (x + wet as f64 * (y - x)) as f32
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Steady-state gain of a sine, measured through the actual filter.
    fn measured_db(settings: &EqSettings, hz: f32) -> f32 {
        let mut eq = Equalizer::new(settings, RATE);
        let mut x: Vec<f32> = (0..RATE)
            .map(|i| (TAU * hz as f64 * i as f64 / RATE as f64).sin() as f32)
            .collect();
        eq.process(&mut x);
        let tail = &x[RATE as usize / 2..];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        20.0 * (rms * std::f32::consts::SQRT_2).log10()
    }

    #[test]
    fn each_band_reaches_its_gain_and_the_curve_matches_the_filter() {
        for (band, &(center, _)) in EQ_BANDS.iter().enumerate() {
            let mut s = EqSettings::default();
            s.set_fraction(band, 0.75);
            assert_eq!(s.gain_db(band), 6.0);
            let hz = match band {
                0 => 30.0,
                5 => 18_000.0,
                _ => center,
            };
            assert!((measured_db(&s, hz) - 6.0).abs() < 0.3, "band {band}");
            for hz in [60.0, 400.0, 3_000.0, 12_000.0] {
                let error = measured_db(&s, hz) - s.response_db(hz, RATE);
                assert!(error.abs() < 0.05, "band {band} at {hz}: {error}");
            }
        }
    }

    #[test]
    fn flat_and_disabled_equalizers_are_bit_exact() {
        let input: Vec<f32> = (0..500).map(|i| (i as f32 * 0.7).sin()).collect();
        let mut disabled = EqSettings {
            enabled: false,
            low_cut: true,
            ..Default::default()
        };
        disabled.set_fraction(2, 1.0);
        for settings in [EqSettings::default(), disabled] {
            let mut x = input.clone();
            Equalizer::new(&settings, RATE).process(&mut x);
            assert_eq!(x, input);
        }
    }

    #[test]
    fn switching_a_band_fades_across_blocks_then_restores_exact_bypass() {
        let mut settings = EqSettings::default();
        let mut eq = Equalizer::new(&settings, RATE);
        settings.set_fraction(5, 1.0);
        eq.update(&settings);
        let mut signal: Vec<_> = [0.1, -0.1].repeat(240);
        eq.process(&mut signal[..80]);
        eq.update(&settings);
        eq.process(&mut signal[80..240]);
        assert!((signal[0] - 0.1).abs() < 0.002);
        assert!(signal[239].abs() > 0.39);
        settings.enabled = false;
        eq.update(&settings);
        eq.process(&mut signal[240..]);
        assert!((signal[239] + signal[240]).abs() < 0.002);
        assert_eq!(signal[479], -0.1);
        assert!(eq.sections[5].is_none());
        assert_eq!(eq.memory[5], [0.0; 2]);
    }

    #[test]
    fn impulse_followed_by_silence_clears_filter_memory() {
        let mut settings = EqSettings {
            low_cut: true,
            ..Default::default()
        };
        settings.set_fraction(0, 1.0);
        let mut eq = Equalizer::new(&settings, RATE);
        eq.process(&mut [1.0]);
        assert_ne!(eq.memory[0], [0.0; 2]);
        let mut silence = vec![0.0; RATE as usize];
        eq.process(&mut silence);
        assert_eq!(eq.memory, [[0.0; 2]; BANDS + 1]);
        assert_eq!(silence.last(), Some(&0.0));
    }

    #[test]
    fn low_cut_removes_rumble_only() {
        let s = EqSettings {
            low_cut: true,
            ..Default::default()
        };
        assert!(measured_db(&s, 20.0) < -20.0);
        assert!(measured_db(&s, 1_000.0).abs() < 0.1);
    }

    #[test]
    fn stays_stable_at_low_sample_rates() {
        let mut s = EqSettings::default();
        s.set_fraction(5, 1.0);
        let mut x = vec![0.5; 8_000];
        Equalizer::new(&s, 8_000).process(&mut x);
        assert!(x.iter().all(|v| v.is_finite() && v.abs() < 10.0));
    }
}
