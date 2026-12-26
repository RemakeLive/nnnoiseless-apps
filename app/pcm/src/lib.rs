#![doc = include_str!("../README.md")]
mod filter;
pub use filter::VoiceFilter;

use anyhow::{bail, ensure, Result};
use nnnoiseless::{engine::Engine, DenoiseState, Resampler, Stream};

pub const MODELS: [&str; 5] = ["rnnoise", "tiny", "base", "small", "i10"];
const FRAME: usize = DenoiseState::FRAME_SIZE;

struct Classic {
    state: Box<DenoiseState<'static>>,
    frame: [f32; FRAME],
    used: usize,
    skip: usize,
    pending: usize,
}
impl Classic {
    fn new() -> Self {
        let state = DenoiseState::new();
        Self {
            skip: state.latency_frames(),
            state,
            frame: [0.; FRAME],
            used: 0,
            pending: 0,
        }
    }
    fn emit(&mut self, out: &mut Vec<f32>) {
        let mut clean = [0.; FRAME];
        self.state.process_frame(&mut clean, &self.frame);
        if self.skip > 0 {
            self.skip -= 1;
        } else {
            let n = self.pending.min(FRAME);
            out.extend(clean[..n].iter().map(|v| v / 32768.));
            self.pending -= n;
        }
        self.used = 0;
    }
}
impl Stream for Classic {
    type Error = std::io::Error;
    fn sample_rate(&self) -> usize {
        48000
    }
    fn latency_samples(&self) -> usize {
        self.state.latency_frames() * FRAME
    }
    fn reset(&mut self) {
        self.state.reset();
        self.skip = self.state.latency_frames();
        self.frame.fill(0.);
        self.used = 0;
        self.pending = 0;
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), Self::Error> {
        self.pending += input.len();
        for &x in input {
            self.frame[self.used] = x * 32768.;
            self.used += 1;
            if self.used == FRAME {
                self.emit(out);
            }
        }
        Ok(())
    }
    fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), Self::Error> {
        while self.pending > 0 {
            self.frame[self.used..].fill(0.);
            self.emit(out);
        }
        Ok(())
    }
}

type Model = Box<dyn Stream<Error = std::io::Error> + Send>;

macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!("../../models/", $name, ".onnx"))
    };
}
fn load(name: &str) -> Result<Model> {
    let engine = match name {
        "rnnoise" => return Ok(Box::new(Classic::new())),
        "i10" => Engine::from_bytes_verified(asset!("i10"))?,
        "tiny" => Engine::from_bytes(asset!("tiny"))?,
        "base" => Engine::from_bytes(asset!("base"))?,
        "small" => Engine::from_bytes(asset!("small"))?,
        _ => bail!("unknown model {name}, choose from {MODELS:?}"),
    };
    Ok(Box::new(engine))
}

// All live processing after the model runs at 48 kHz.
const RAMP: usize = 240; // 5 ms to de-zipper slider changes
pub const LOOKAHEAD: usize = 48; // 1 ms of additional live latency
const PEAK_WINDOW: usize = 480; // hold peaks for 10–20 ms across two windows
const RELEASE_STEP: f32 = 1. / 4800.; // at most 100 ms back to unity

struct LiveGain {
    target: f32,
    current: f32,
    remaining: usize,
    peak: f32,
    previous_peak: f32,
    window_pos: usize,
    attenuation: f32,
    // Delay the signal while smoothing the limiter's gain over the same interval.
    delay: [(f32, f32); LOOKAHEAD],
    cursor: usize,
    gain_sum: f64,
}

impl Default for LiveGain {
    fn default() -> Self {
        Self {
            target: 0.,
            current: 0.,
            remaining: 0,
            peak: 0.,
            previous_peak: 0.,
            window_pos: 0,
            attenuation: 1.,
            delay: [(0., 1.); LOOKAHEAD],
            cursor: 0,
            gain_sum: LOOKAHEAD as f64,
        }
    }
}

impl LiveGain {
    fn apply(&mut self, samples: &mut [f32], linear: f32) -> bool {
        if samples.is_empty() {
            return false;
        }
        if self.target == 0. {
            // A saved setting applies to the first sample, with no startup ramp.
            self.current = linear;
            self.target = linear;
        } else if self.target != linear {
            self.target = linear;
            self.remaining = RAMP;
        }
        let mut limited = false;
        for sample in samples {
            if self.remaining > 0 {
                self.current += (self.target - self.current) / self.remaining as f32;
                self.remaining -= 1;
            }
            let x = *sample * self.current;
            let x = if x.is_finite() { x } else { 0. };

            // Holding each peak for longer than the delay guarantees that all
            // gains in the moving average protect that peak when it emerges.
            // Holding across zero crossings avoids flattening each half-cycle.
            self.peak = self.peak.max(x.abs());
            let ceiling = self.peak.max(self.previous_peak).max(1.).recip();
            self.attenuation = (self.attenuation + RELEASE_STEP).min(ceiling);
            self.window_pos += 1;
            if self.window_pos == PEAK_WINDOW {
                self.previous_peak = self.peak;
                self.peak = 0.;
                self.window_pos = 0;
            }

            let (old, gain) = self.delay[self.cursor];
            self.delay[self.cursor] = (x, self.attenuation);
            self.cursor = (self.cursor + 1) % LOOKAHEAD;
            self.gain_sum += f64::from(self.attenuation) - f64::from(gain);
            let scale = (self.gain_sum / LOOKAHEAD as f64) as f32;
            limited |= scale < 1.;
            *sample = (old * scale).clamp(-1., 1.);
        }
        limited
    }
}

// Allow 24 dB of float headroom while rejecting non-finite or implausible
// samples before they spread through the resampler or model state.
pub fn sanitize(x: f32) -> f32 {
    if x.abs() <= 16. {
        x
    } else {
        0.
    }
}

pub struct Pipeline {
    model: Model,
    converter: Option<Resampler>,
    mono: Vec<f32>,
    repaired: Vec<f32>,
    gain: LiveGain,
}
impl Pipeline {
    pub fn new(name: &str, rate: u32) -> Result<Self> {
        ensure!(rate > 0, "invalid sample rate");
        let model = load(name)?;
        let delay = model.latency_samples();
        eprintln!("{name} input={rate}Hz algorithmic_delay={delay} samples @48kHz");
        Ok(Self {
            model,
            converter: (rate != 48000).then(|| Resampler::new(rate as f64, 48000., 1)),
            mono: Vec::new(),
            repaired: Vec::new(),
            gain: LiveGain::default(),
        })
    }
    /// Live only. Returns whether peak protection was active in this block.
    pub fn apply_gain(&mut self, samples: &mut [f32], linear: f32) -> bool {
        self.gain.apply(samples, linear)
    }

    pub fn push(&mut self, input: &[f32], last: bool, out: &mut Vec<f32>) -> Result<()> {
        let input = if input.iter().all(|&x| sanitize(x) == x) {
            input
        } else {
            self.repaired.clear();
            self.repaired.extend(input.iter().copied().map(sanitize));
            &self.repaired
        };
        let audio = if let Some(r) = &mut self.converter {
            self.mono.clear();
            r.process(input, &mut self.mono);
            if last {
                r.flush(&mut self.mono);
            }
            &self.mono[..]
        } else {
            input
        };
        self.model.process(audio, out)?;
        if last {
            self.model.finish(out)?;
        }
        Ok(())
    }
}

#[test]
fn student_streams_drain_and_reset() {
    for name in &MODELS[1..] {
        let mut model = load(name).unwrap();
        assert_eq!(
            model.latency_samples(),
            if *name == "i10" { 704 } else { 512 }
        );
        let input = vec![0.02; 1499];
        let mut expected = Vec::new();
        model.process(&input, &mut expected).unwrap();
        model.finish(&mut expected).unwrap();
        assert_eq!(expected.len(), input.len());
        model.reset();
        let mut actual = Vec::new();
        for chunk in input.chunks(137) {
            model.process(chunk, &mut actual).unwrap();
        }
        model.finish(&mut actual).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn partial_frames_preserve_duration() {
    for size in [1, 479, 480, 481, 1477, 48000] {
        let mut model = Pipeline::new("rnnoise", 48000).unwrap();
        let mut samples = Vec::new();
        for chunk in vec![0.025; size].chunks(137) {
            model.push(chunk, false, &mut samples).unwrap();
        }
        model.push(&[], true, &mut samples).unwrap();
        assert_eq!(samples.len(), size);
    }
}

#[test]
fn live_gain_is_linear_below_full_scale_with_one_ms_delay() {
    let input = [0.1234567, -0.125, 0., 0.4];
    for db in [-6., 0., 6.] {
        let linear = 10f32.powf(db / 20.);
        let mut samples = input.to_vec();
        samples.resize(input.len() + LOOKAHEAD, 0.);
        let mut pipeline = Pipeline::new("rnnoise", 48000).unwrap();
        assert!(!pipeline.apply_gain(&mut samples, linear));
        assert_eq!(samples[..LOOKAHEAD], [0.; 48]);
        assert_eq!(samples[LOOKAHEAD..], input.map(|x| x * linear));
    }
}

#[test]
fn live_gain_ramps_across_blocks_and_returns_to_unity() {
    let mut gain = LiveGain::default();
    gain.apply(&mut [0.25; LOOKAHEAD], 1.);
    for (from, to) in [(1., 1.95), (1.95, 0.5), (0.5, 1.)] {
        let mut samples = [0.25; RAMP + LOOKAHEAD + 1];
        for block in samples.chunks_mut(17) {
            assert!(!gain.apply(block, to));
        }
        assert_eq!(samples[..LOOKAHEAD], [0.25 * from; LOOKAHEAD]);
        assert_eq!(samples[RAMP + LOOKAHEAD - 1..], [0.25 * to; 2]);
        for pair in samples.windows(2) {
            assert!((pair[1] - pair[0]).abs() < 0.002);
        }
    }
}

#[test]
fn loud_tone_is_attenuated_without_flattening_or_block_artifacts() {
    let mut gain = LiveGain::default();
    let cycle: [f32; 48] = std::array::from_fn(|i| (std::f32::consts::TAU * i as f32 / 48.).sin());
    let mut samples = cycle.repeat(100);
    let mut whole = samples.clone();
    assert!(LiveGain::default().apply(&mut whole, 1.9952623));
    for block in samples.chunks_mut(137) {
        assert!(gain.apply(block, 1.9952623));
    }
    assert_eq!(whole, samples);
    assert!(samples.iter().all(|x| x.abs() <= 1.));
    for (actual, expected) in samples[LOOKAHEAD + 48..].iter().zip(cycle.iter().cycle()) {
        assert!((actual - expected).abs() < 1e-6);
    }
    // Return to exactly the requested gain after a transient.
    gain.apply(&mut [0.; 6000], 1.9952623);
    let mut quiet = [0.1; LOOKAHEAD + 1];
    assert!(!gain.apply(&mut quiet, 1.9952623));
    assert_eq!(quiet[LOOKAHEAD], 0.1 * 1.9952623);
}

#[test]
fn limiter_anticipates_a_peak_at_a_block_boundary() {
    let mut gain = LiveGain::default();
    let mut before = [0.5; PEAK_WINDOW - 1];
    assert!(!gain.apply(&mut before, 1.));
    assert!(gain.apply(&mut [2.], 1.));
    let mut next = [0.5; LOOKAHEAD];
    assert!(gain.apply(&mut next, 1.));
    assert_eq!(next[LOOKAHEAD - 1], 1.);
    // The previous samples fade toward half gain before the isolated peak.
    let fade = &next[..LOOKAHEAD - 1];
    assert_eq!(fade.last(), Some(&0.25));
    assert!(fade.windows(2).all(|p| p[0] > p[1] && p[0] - p[1] < 0.006));
}

#[test]
fn invalid_samples_do_not_poison_the_stream() {
    assert!(Pipeline::new("rnnoise", 0).is_err());
    for (name, rate) in [("rnnoise", 44100), ("i10", 48000)] {
        let mut damaged = [0.05; 1500];
        damaged[..4].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX]);
        let mut actual = vec![];
        let mut expected = vec![];
        let mut pipeline = Pipeline::new(name, rate).unwrap();
        pipeline.push(&damaged[..500], false, &mut actual).unwrap();
        pipeline.push(&damaged[500..], true, &mut actual).unwrap();
        damaged[..4].fill(0.);
        let mut reference = Pipeline::new(name, rate).unwrap();
        reference
            .push(&damaged[..500], false, &mut expected)
            .unwrap();
        reference
            .push(&damaged[500..], true, &mut expected)
            .unwrap();
        assert!(!actual.is_empty());
        assert_eq!(actual, expected);
    }
}
