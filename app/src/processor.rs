//! Keep model inference off the PipeWire loop. Each independent stream owns
//! one model and one worker. Only a fixed pool of buffers crosses the channels.
use crate::{devices::Feedback, dsp::Pipeline, lang::tr};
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
}

impl Processor {
    const CAPACITY: usize = 8;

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
        })
    }

    pub fn submit(&mut self, samples: &[f32], last: bool) -> Result<()> {
        ensure!(!samples.is_empty(), "empty inference block");
        let mut block = self.free.pop().context("inference queue full")?;
        block.input.clear();
        block.input.extend_from_slice(samples);
        block.last = last;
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
        // Bound queued work in frames as well as blocks. Otherwise each
        // catch-up batch could itself add another long delay under load.
        let busy = self.free.is_empty() || self.in_flight >= 2400;
        if busy || !self.pending.is_empty() {
            self.pending.extend_from_slice(input);
            let excess = self.pending.len().saturating_sub(2400.max(input.len()));
            self.dropped |= excess > 0;
            self.pending.drain(..excess);
            if busy {
                return Ok(());
            }
            let mut pending = std::mem::take(&mut self.pending);
            self.submit(&pending, false)?;
            pending.clear();
            self.pending = pending;
        } else if !input.is_empty() {
            self.submit(input, false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overloaded_graph_keeps_recent_audio_and_reports_loss_once() -> Result<()> {
        // Hold jobs instead of servicing them to simulate a stalled model.
        let (sender, jobs) = mpsc::sync_channel(Processor::CAPACITY);
        let (done, receiver) = mpsc::sync_channel(Processor::CAPACITY);
        let mut stream = Processor {
            sender,
            receiver,
            free: (0..Processor::CAPACITY).map(|_| Block::default()).collect(),
            pending: Vec::new(),
            in_flight: 0,
            dropped: false,
        };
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
        assert_eq!(newest.input.first(), Some(&7.));
        assert_eq!(newest.input.last(), Some(&11.));
        Ok(())
    }
}
