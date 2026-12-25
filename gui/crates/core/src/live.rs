//! The live chain: input gain, equalizer, model and output gain, one block at a time.

use crate::{
    ramp::Ramp, Audio, DenoiseStream, Denoiser, Device, Equalizer, Error, Job, JobEvent, Param,
    Playback, Ports, Settings, Track, STREAM_RATE,
};
use std::{ops::ControlFlow, time::Instant};

/// Duration of one [`LiveFrame`].
pub const SECONDS_PER_COLUMN: f32 = 0.025;
const COLUMN: usize = (STREAM_RATE as f32 * SECONDS_PER_COLUMN) as usize;
/// The take stops growing here, at about 115 MB. Processing continues.
const MAX_TAKE: usize = 5 * 60 * STREAM_RATE as usize;

/// What the user hears while live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Monitor {
    /// The default, since speakers next to a microphone feed back.
    #[default]
    Off,
    Input,
    Output,
}

#[derive(Clone, Debug)]
pub struct LiveConfig {
    pub input: Device,
    pub output: Device,
    pub monitor: Monitor,
    /// The virtual cable that receives the output.
    pub cable: Option<Device>,
    pub settings: Settings,
}

/// Changes sent to a running live job.
#[derive(Clone, Debug)]
pub enum LiveControl {
    Settings(Box<Settings>),
    Monitor(Monitor),
    Cable(Option<Device>),
}

/// One column of the display. Input and output cover the same instant.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveFrame {
    /// Peak and RMS of the raw microphone signal.
    pub input: (f32, f32),
    /// Peak and RMS after the whole chain.
    pub output: (f32, f32),
    pub speech: Option<f32>,
    /// Delay added by the model.
    pub latency_ms: f32,
    /// Processing time as a fraction of real time.
    pub load: f32,
    /// Whether capture or playback lost audio.
    pub dropped: bool,
}

struct Chain<'a> {
    denoiser: &'a dyn Denoiser,
    settings: Settings,
    input_gain: Ramp,
    output_gain: Ramp,
    eq: Equalizer,
    stream: Box<dyn DenoiseStream>,
    block: Vec<f32>,
}

fn gain(settings: &Settings, param: Param) -> f32 {
    10f32.powf(settings.get(param) / 20.0)
}

impl<'a> Chain<'a> {
    fn new(denoiser: &'a dyn Denoiser, settings: Settings) -> Result<Self, Error> {
        Ok(Self {
            denoiser,
            input_gain: Ramp::new(gain(&settings, Param::InputGain)),
            output_gain: Ramp::new(gain(&settings, Param::OutputGain)),
            eq: Equalizer::new(&settings.eq, STREAM_RATE),
            stream: denoiser.open(&settings)?,
            settings,
            block: Vec::new(),
        })
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<(), Error> {
        self.block.clear();
        self.block
            .extend(input.iter().map(|s| s * self.input_gain.next()));
        self.eq.process(&mut self.block);
        let start = output.len();
        self.stream.process(&self.block, output)?;
        self.amplify(&mut output[start..]);
        Ok(())
    }

    fn finish(&mut self, output: &mut Vec<f32>) -> Result<(), Error> {
        let start = output.len();
        self.stream.finish(output)?;
        self.amplify(&mut output[start..]);
        Ok(())
    }

    fn amplify(&mut self, samples: &mut [f32]) {
        for s in samples {
            *s *= self.output_gain.next();
        }
    }

    /// Reopening drains the old stream first, which keeps input and output aligned.
    fn update(&mut self, settings: Settings, output: &mut Vec<f32>) -> Result<(), Error> {
        let reopen = settings.model != self.settings.model || !self.stream.update(&settings);
        if reopen {
            let next = self.denoiser.open(&settings)?;
            self.finish(output)?;
            self.stream = next;
        }
        self.input_gain
            .set(gain(&settings, Param::InputGain), STREAM_RATE);
        self.output_gain
            .set(gain(&settings, Param::OutputGain), STREAM_RATE);
        self.eq.update(&settings.eq);
        self.settings = settings;
        Ok(())
    }
}

/// Pairs input with the output that belongs to it.
#[derive(Default)]
struct Recorder {
    input: Vec<f32>,
    output: Vec<f32>,
    /// Samples at the front of both buffers that were already measured.
    shown: usize,
    /// Aligned input and output since the start.
    take: (Vec<f32>, Vec<f32>),
}

impl Recorder {
    fn columns(&mut self, mut emit: impl FnMut((f32, f32), (f32, f32))) {
        let ready = self.input.len().min(self.output.len());
        while self.shown + COLUMN <= ready {
            let range = self.shown..self.shown + COLUMN;
            emit(
                measure(&self.input[range.clone()]),
                measure(&self.output[range]),
            );
            self.shown += COLUMN;
        }
        self.store(self.shown);
        self.shown = 0;
    }

    /// Moves aligned samples from the working buffers to the take.
    fn store(&mut self, count: usize) {
        let keep = count.min(MAX_TAKE - self.take.0.len());
        self.take.0.extend_from_slice(&self.input[..keep]);
        self.take.1.extend_from_slice(&self.output[..keep]);
        self.input.drain(..count);
        self.output.drain(..count);
    }
}

fn measure(samples: &[f32]) -> (f32, f32) {
    let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    let energy: f32 = samples.iter().map(|s| s * s).sum();
    (peak, (energy / samples.len() as f32).sqrt())
}

/// Runs until the job is cancelled, then returns the take.
pub(crate) fn live(
    config: LiveConfig,
    ports: &Ports,
    job: &mut Job<'_>,
) -> Result<JobEvent, Error> {
    let mut chain = Chain::new(&*ports.denoiser, config.settings)?;
    let mut monitor = config.monitor;
    let mut cable = config.cable;
    let mut recorder = Recorder::default();
    let mut load = 0.0;
    let mut dropped = false;

    let mut on_block = |raw: &[f32], play: &mut Playback, lost: bool| {
        let start = recorder.output.len();
        dropped |= lost;
        // Moving a knob queues many settings. Only the newest matters.
        play.reset_listen = false;
        let mut settings = None;
        while let Ok(control) = job.control.try_recv() {
            match control {
                LiveControl::Settings(s) => settings = Some(*s),
                LiveControl::Monitor(m) => {
                    play.reset_listen |= monitor != m;
                    monitor = m;
                }
                LiveControl::Cable(c) => cable = c,
            }
        }
        if let Some(settings) = settings {
            chain.update(settings, &mut recorder.output)?;
        }
        if !raw.is_empty() {
            let began = Instant::now();
            recorder.input.extend_from_slice(raw);
            chain.process(raw, &mut recorder.output)?;
            let budget = raw.len() as f32 / STREAM_RATE as f32;
            load += 0.1 * (began.elapsed().as_secs_f32() / budget - load);
        }
        match monitor {
            Monitor::Off => {}
            Monitor::Input => play.listen.extend_from_slice(raw),
            Monitor::Output => play.listen.extend_from_slice(&recorder.output[start..]),
        }
        if cable.is_some() {
            play.cable.extend_from_slice(&recorder.output[start..]);
        }
        play.cable_to.clone_from(&cable);
        let speech = chain.stream.speech();
        let latency = chain.stream.latency_samples();
        recorder.columns(|input, output| {
            (job.emit)(JobEvent::Live(LiveFrame {
                input,
                output,
                speech,
                latency_ms: latency as f32 * 1000.0 / STREAM_RATE as f32,
                load,
                dropped: std::mem::take(&mut dropped),
            }));
        });
        Ok(if (job.cancelled)() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        })
    };
    let capture_error = ports
        .host
        .capture(&config.input, &config.output, &mut on_block)
        .err();

    let finish_error = chain.finish(&mut recorder.output).err();
    let error = capture_error.or(finish_error);
    recorder.store(recorder.input.len().min(recorder.output.len()));
    let (input, output) = recorder.take;
    let track = |samples| Audio::new(STREAM_RATE, vec![samples]).map(Track::new);
    if input.is_empty() {
        return Err(error.unwrap_or_else(|| Error::Invalid("The microphone sent no audio".into())));
    }
    Ok(JobEvent::Take {
        input: track(input)?,
        output: track(output)?,
        settings: Box::new(chain.settings),
        error,
    })
}
