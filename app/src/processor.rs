//! Keep model inference off the PipeWire loop. Each independent stream owns
//! one model and one worker. Only a fixed pool of buffers crosses the channels.
use crate::{
    audio::Feedback,
    devices::Fade,
    dsp::{Pipeline, LOOKAHEAD},
    lang::tr,
};
use anyhow::{ensure, Context, Result};
use std::sync::{mpsc, Arc};

#[derive(Default, Debug)]
struct Block {
    input: Vec<f32>,
    output: Vec<f32>,
    last: bool,
}

pub struct Processor {
    sender: mpsc::SyncSender<Block>,
    receiver: mpsc::Receiver<Result<Block>>,
    free: Vec<Block>,
    pending: Vec<f32>,
    in_flight: usize,
    dropped: bool,
    buffered: usize,
    splice: bool,
    fade: Fade,
}

impl Processor {
    const CAPACITY: usize = 8;
    const MAX_FRAMES: usize = 2400; // 50 ms at 48 kHz

    /// Old audio still in the worker, model or limiter on a live 48 kHz stream.
    pub fn backlog(&self) -> usize {
        self.buffered + self.pending.len() + LOOKAHEAD
    }

    fn busy(&self) -> bool {
        self.free.is_empty() || self.in_flight >= Self::MAX_FRAMES
    }

    pub fn live(model: &str, feedback: &Arc<Feedback>) -> Result<Self> {
        Self::new(
            Pipeline::new(model, 48000)?,
            usize::MAX,
            Some(feedback.clone()),
        )
    }

    pub fn verification(pipeline: Pipeline, block_size: usize) -> Result<Self> {
        Self::new(pipeline, block_size, None)
    }

    fn new(mut pipeline: Pipeline, block_size: usize, live: Option<Arc<Feedback>>) -> Result<Self> {
        let (sender, jobs) = mpsc::sync_channel::<Block>(Self::CAPACITY);
        let (done, receiver) = mpsc::sync_channel(Self::CAPACITY);
        std::thread::Builder::new()
            .name("denoise-dsp".into())
            .spawn(move || {
                while let Ok(mut block) = jobs.recv() {
                    block.output.clear();
                    let result = (|| -> Result<Block> {
                        // Preserve the offline resampler's exact input boundaries.
                        let mut chunks = block.input.chunks(block_size).peekable();
                        while let Some(chunk) = chunks.next() {
                            pipeline.push(
                                chunk,
                                block.last && chunks.peek().is_none(),
                                &mut block.output,
                            )?;
                        }
                        if let Some(fb) = &live {
                            if pipeline.apply_gain(&mut block.output, fb.gain()) {
                                fb.mark_limited();
                            }
                        }
                        Ok(block)
                    })();
                    let failed = result.is_err();
                    // Dropping the receiver cancels outstanding work at the next
                    // block boundary. No join or blocking send on the graph thread.
                    if done.send(result).is_err() || failed {
                        return;
                    }
                }
            })?;
        Ok(Self {
            sender,
            receiver,
            free: (0..Self::CAPACITY).map(|_| Block::default()).collect(),
            pending: Vec::new(),
            in_flight: 0,
            dropped: false,
            buffered: 0,
            splice: false,
            fade: Fade::default(),
        })
    }

    pub fn submit(&mut self, samples: &[f32], last: bool) -> Result<()> {
        ensure!(!samples.is_empty(), "empty inference block");
        let mut block = self.free.pop().context("inference queue full")?;
        block.input.clear();
        block.input.extend_from_slice(samples);
        // Mark the cut on the retained input, never on an older result
        // that happened to arrive while the worker was falling behind.
        if std::mem::take(&mut self.splice) {
            // A trimmed pending block always has at least MAX_FRAMES samples.
            self.fade.discontinuity(48);
            for x in block.input.iter_mut().take(48) {
                *x = self.fade.process(crate::dsp::sanitize(*x));
            }
        }
        self.fade
            .process(crate::dsp::sanitize(samples[samples.len() - 1]));
        block.last = last;
        self.buffered += samples.len();
        self.in_flight += samples.len();
        self.sender
            .try_send(block)
            .map_err(|_| anyhow::anyhow!(tr("panic")))
    }

    fn collect(&mut self, result: Result<Block>, output: &mut Vec<f32>) -> Result<bool> {
        let block = result?;
        output.extend_from_slice(&block.output);
        let last = block.last;
        self.in_flight -= block.input.len();
        // Only used for live input. Verification can have a different input rate.
        self.buffered = self.buffered.saturating_sub(block.output.len());
        self.free.push(block);
        Ok(last)
    }

    /// Append all completed audio in order, returning true on the final block.
    pub fn poll(&mut self, output: &mut Vec<f32>) -> Result<bool> {
        let mut last = false;
        loop {
            match self.receiver.try_recv() {
                Ok(result) => last |= self.collect(result, output)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(last),
                Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!(tr("panic")),
            }
        }
    }

    // Only used after recording ends or in deterministic tests.
    pub fn drain(&mut self, output: &mut Vec<f32>) -> Result<()> {
        while self.free.len() < Self::CAPACITY {
            let result = self.receiver.recv().context(tr("panic"))?;
            self.collect(result, output)?;
        }
        Ok(())
    }

    pub fn take_dropped(&mut self) -> bool {
        std::mem::take(&mut self.dropped)
    }

    pub fn update(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<()> {
        output.clear();
        self.poll(output)?;
        // Dispatch the backlog first. An idle poll must never trim a large
        // quantum, and a newly available slot can save the entire batch.
        if !self.busy() && !self.pending.is_empty() {
            let mut pending = std::mem::take(&mut self.pending);
            self.submit(&pending, false)?;
            pending.clear();
            self.pending = pending;
        }
        if !input.is_empty() {
            if !self.busy() {
                return self.submit(input, false);
            }
            let limit = Self::MAX_FRAMES.max(self.pending.len()).max(input.len());
            self.pending.extend_from_slice(input);
            let excess = self.pending.len().saturating_sub(limit);
            if excess > 0 {
                self.dropped = true;
                self.splice = true;
                self.pending.drain(..excess);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stalled() -> (
        Processor,
        mpsc::Receiver<Block>,
        mpsc::SyncSender<Result<Block>>,
    ) {
        // Hold jobs instead of servicing them to simulate a stalled model.
        let (sender, jobs) = mpsc::sync_channel(Processor::CAPACITY);
        let (done, receiver) = mpsc::sync_channel(Processor::CAPACITY);
        let stream = Processor {
            sender,
            receiver,
            free: (0..Processor::CAPACITY).map(|_| Block::default()).collect(),
            pending: Vec::new(),
            in_flight: 0,
            dropped: false,
            buffered: 0,
            splice: false,
            fade: Fade::default(),
        };
        (stream, jobs, done)
    }

    #[test]
    fn empty_polls_preserve_large_quanta_and_recovery_preserves_order() -> Result<()> {
        for size in [2048, 4096] {
            let (mut stream, jobs, done) = stalled();
            let mut clean = Vec::new();
            stream.update(&[0.; 2400], &mut clean)?;
            stream.update(&vec![0.25; size], &mut clean)?;
            stream.update(&[], &mut clean)?;
            assert_eq!(stream.pending.len(), size);
            done.try_send(Ok(jobs.try_recv()?)).unwrap();
            stream.update(&vec![0.5; size], &mut clean)?;
            let first = jobs.try_recv()?;
            assert_eq!(first.input, vec![0.25; size]);
            done.try_send(Ok(first)).unwrap();
            stream.update(&[], &mut clean)?;
            assert_eq!(jobs.try_recv()?.input, vec![0.5; size]);
            assert!(!stream.take_dropped());
        }
        Ok(())
    }

    #[test]
    fn overloaded_graph_keeps_recent_audio_and_reports_loss_once() -> Result<()> {
        let (mut stream, jobs, done) = stalled();
        let mut clean = Vec::new();
        for i in 0..12 {
            stream.update(&[i as f32; 480], &mut clean)?;
        }
        assert_eq!(stream.in_flight, 2400);
        assert_eq!(stream.pending.len(), 2400);
        assert!(stream.take_dropped());
        assert!(!stream.take_dropped());
        for i in 0..5 {
            let mut job = jobs.try_recv()?;
            job.output.push(i as f32);
            done.try_send(Ok(job)).unwrap();
        }
        stream.update(&[], &mut clean)?;
        assert_eq!(clean, [0., 1., 2., 3., 4.]);
        let newest = jobs.try_recv()?;
        assert!(newest.input[0] > 4. && newest.input[0] < 4.1);
        assert!(newest.input[..48].windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(newest.input[47], 7.);
        assert_eq!(newest.input.last(), Some(&11.));
        Ok(())
    }
}
