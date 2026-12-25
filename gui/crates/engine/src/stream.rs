//! Adapters for the models that already implement the library's streaming trait.

use crate::models::invalid;
use gui_core::{Audio, DenoiseStream, Error, ModelId, Progress, Settings, STREAM_RATE};
use nnnoiseless::{Resampler, Stream};

/// A stream without parameters of its own.
pub(crate) struct Fixed<S> {
    pub inner: S,
    pub model: ModelId,
}

impl<S: Stream> DenoiseStream for Fixed<S>
where
    S::Error: std::fmt::Display,
{
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<(), Error> {
        self.inner.process(input, output).map_err(invalid)
    }

    fn finish(&mut self, output: &mut Vec<f32>) -> Result<(), Error> {
        self.inner.finish(output).map_err(invalid)
    }

    fn update(&mut self, settings: &Settings) -> bool {
        settings.model == self.model
    }

    fn latency_samples(&self) -> usize {
        self.inner.latency_samples()
    }

    fn speech(&self) -> Option<f32> {
        None
    }
}

/// Converts one channel to the stream rate, keeping its duration.
pub(crate) fn resample(samples: &[f32], rate: u32) -> Vec<f32> {
    if rate == STREAM_RATE {
        return samples.to_vec();
    }
    // Audio bounds the full 48 kHz projection. Leave room for rounding at
    // flush and feed chunks so the resampler need not copy the entire file.
    let expected = (samples.len() as f64 * STREAM_RATE as f64 / rate as f64).round() as usize;
    let mut out = Vec::with_capacity(expected + 8);
    let mut resampler = Resampler::to_denoiser_rate(rate as f64, 1);
    for chunk in samples.chunks(4096) {
        resampler.process(chunk, &mut out);
    }
    resampler.flush(&mut out);
    out.resize(expected.max(1), 0.0);
    out
}

/// Processes a file with an independent stream per channel.
pub(crate) fn denoise(
    open: &mut dyn FnMut() -> Result<Box<dyn DenoiseStream>, Error>,
    audio: &Audio,
    progress: Progress<'_>,
) -> Result<Audio, Error> {
    const CHUNK: usize = STREAM_RATE as usize / 10;
    let count = audio.channels().len();
    let mut channels = Vec::with_capacity(count);
    for (c, samples) in audio.channels().iter().enumerate() {
        let input = resample(samples, audio.rate());
        let mut stream = open()?;
        let mut output = Vec::with_capacity(input.len());
        for (i, chunk) in input.chunks(CHUNK).enumerate() {
            let done = (i * CHUNK) as f32 / input.len() as f32;
            if progress((c as f32 + done) / count as f32).is_break() {
                return Err(Error::Cancelled);
            }
            stream.process(chunk, &mut output)?;
        }
        stream.finish(&mut output)?;
        channels.push(output);
    }
    Audio::new(STREAM_RATE, channels)
}
