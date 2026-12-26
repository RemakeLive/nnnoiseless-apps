use crate::{load, sanitize, Model};
use std::collections::VecDeque;
use std::io;

// The largest hop is 512 samples. The maximum buffered input is
// the delay plus an incomplete hop, either 704 + 319 (i10) or 512 + 511 (students).
const CHUNK: usize = 512;

/// One live direction of a call. Run on the host's audio processing worker.
/// Drop the filter when the stream closes. No device or network access.
pub struct VoiceFilter {
    model: Model,
    pending: VecDeque<f32>,
    scratch: Vec<f32>,
}

impl VoiceFilter {
    /// Normalized mono f32 PCM in and out.
    pub const SAMPLE_RATE: u32 = 48_000;
    /// Total delay, including packetization. Independent of host block size.
    pub const DELAY: usize = 1024;

    /// Load one of the embedded [models](crate::MODELS) before starting audio.
    pub fn new(model: &str) -> anyhow::Result<Self> {
        let mut pending = VecDeque::with_capacity(Self::DELAY + CHUNK);
        pending.resize(Self::DELAY, 0.);
        Ok(Self {
            model: load(model)?,
            pending,
            scratch: Vec::with_capacity(2 * CHUNK),
        })
    }

    /// Discard buffered speech and model history on mute, device change,
    /// disconnect or before reusing this instance for a different stream.
    pub fn reset(&mut self) {
        self.model.reset();
        self.pending.clear();
        self.pending.resize(Self::DELAY, 0.);
        self.scratch.clear();
    }

    /// Replace an arbitrary block with equally many delayed samples.
    /// The first DELAY samples are silence. Errors silence the entire block
    /// and reset the stream so the caller never sends unfiltered input.
    pub fn process(&mut self, samples: &mut [f32]) -> io::Result<()> {
        for chunk in samples.chunks_mut(CHUNK) {
            for sample in chunk.iter_mut() {
                *sample = sanitize(*sample);
            }
            self.scratch.clear();
            if let Err(error) = self.model.process(chunk, &mut self.scratch) {
                samples.fill(0.);
                self.reset();
                return Err(error);
            }
            self.pending.extend(self.scratch.iter().copied());
            if !(chunk.len()..=Self::DELAY + chunk.len()).contains(&self.pending.len()) {
                samples.fill(0.);
                self.reset();
                return Err(io::Error::other("unexpected denoiser latency"));
            }
            let output = self.pending.drain(..chunk.len());
            for (dst, src) in chunk.iter_mut().zip(output) {
                *dst = src;
            }
        }
        Ok(())
    }
}
