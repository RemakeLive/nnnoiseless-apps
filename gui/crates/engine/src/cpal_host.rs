//! Microphone capture and monitoring through cpal.
//!
//! Callbacks move samples through lock-free rings and count losses. Apart from
//! device startup, other work runs on the thread that called [`LiveHost::capture`].

use crate::cables::is_cable;
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    BufferSize, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
};
use gui_core::{Device, Devices, Error, LiveHost, OnBlock, Playback, STREAM_RATE};
use nnnoiseless::Resampler;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

/// Room for a slow model load without losing audio.
const CAPTURE_SECONDS: f32 = 1.0;
/// Playback starts with this much queued, and never lets more than the maximum pile up.
const PLAY_AHEAD_SECONDS: f32 = 0.03;
const PLAY_MAX_SECONDS: f32 = 0.15;
const START_TIMEOUT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(3);

/// The default sound system of the platform.
pub struct CpalHost;

fn error(what: &str, e: cpal::Error) -> Error {
    Error::Io(format!("{what}: {e}"))
}

/// Runs an expression with `T` bound to the sample type of a format.
macro_rules! with_sample_type {
    ($format:expr, $T:ident => $body:expr) => {
        match $format {
            SampleFormat::I8 => {
                type $T = i8;
                $body
            }
            SampleFormat::I16 => {
                type $T = i16;
                $body
            }
            SampleFormat::I24 => {
                type $T = cpal::I24;
                $body
            }
            SampleFormat::I32 => {
                type $T = i32;
                $body
            }
            SampleFormat::U8 => {
                type $T = u8;
                $body
            }
            SampleFormat::U16 => {
                type $T = u16;
                $body
            }
            SampleFormat::F32 => {
                type $T = f32;
                $body
            }
            SampleFormat::F64 => {
                type $T = f64;
                $body
            }
            other => Err(Error::Invalid(format!("Unsupported sample format {other}"))),
        }
    };
}

/// Prefers the stream rate, which avoids resampling, over the device default.
fn choose(
    default: SupportedStreamConfig,
    mut supported: impl Iterator<Item = SupportedStreamConfigRange>,
) -> SupportedStreamConfig {
    if default.sample_rate() == STREAM_RATE {
        return default;
    }
    supported
        .find_map(|range| {
            let same = range.channels() == default.channels()
                && range.sample_format() == default.sample_format();
            same.then(|| range.try_with_sample_rate(STREAM_RATE))?
        })
        .unwrap_or(default)
}

/// Asks for 10 ms blocks. Sound servers otherwise buffer up to two seconds.
fn low_latency(config: &SupportedStreamConfig) -> StreamConfig {
    let mut stream = config.config();
    let frames = config.sample_rate() / 100;
    stream.buffer_size = match *config.buffer_size() {
        SupportedBufferSize::Range { min, max } if min <= max => {
            BufferSize::Fixed(frames.clamp(min, max))
        }
        _ => BufferSize::Default,
    };
    stream
}

fn find(device: &Device, default: Option<cpal::Device>, what: &str) -> Result<cpal::Device, Error> {
    let id = |d: &cpal::Device| d.id().map(|id| id.to_string()).unwrap_or_default();
    if device.id.is_none() && default.as_ref().is_some_and(|d| is_cable(&id(d))) {
        // Following it would send our own output back to us.
        return Err(Error::Invalid(format!(
            "{what}: the system default is a virtual cable. Choose a real device"
        )));
    }
    match &device.id {
        None => default,
        Some(id) => id
            .parse()
            .ok()
            .and_then(|id| cpal::default_host().device_by_id(&id)),
    }
    .ok_or_else(|| Error::Io(format!("{what} \"{}\" is not available", device.name)))
}

/// CPAL's build timeout does not cover play(), which waits for the first
/// record data on PulseAudio. A late stream is dropped on the opener thread.
fn start_stream<T: Send + 'static>(
    what: &str,
    timeout: Duration,
    open: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let (sender, receiver) = mpsc::sync_channel(0);
    std::thread::Builder::new()
        .spawn(move || {
            let _ = sender.send(open());
        })
        .map_err(|e| Error::Io(format!("{what}: {e}")))?;
    receiver.recv_timeout(timeout).map_err(|e| match e {
        mpsc::RecvTimeoutError::Timeout => Error::Io(format!("{what}: timed out starting audio")),
        mpsc::RecvTimeoutError::Disconnected => Error::Io(format!("{what}: startup failed")),
    })?
}

/// Plays on `to`, which is opened the first time there is something to play.
fn play_on(
    sink: &mut Option<Output>,
    to: &Device,
    samples: &[f32],
    events: &Events,
) -> Result<(), Error> {
    if samples.is_empty() {
        return Ok(());
    }
    if sink.is_none() {
        let to = to.clone();
        let events = events.clone();
        *sink = Some(start_stream("Output", START_TIMEOUT, move || {
            Output::open(&to, events)
        })?);
    }
    if let Some(sink) = sink {
        sink.write(samples, &events.losses);
    }
    Ok(())
}

/// All streams in one capture share the same loss indicator.
#[derive(Clone)]
struct Events {
    errors: mpsc::Sender<Error>,
    losses: Arc<AtomicUsize>,
}

impl Events {
    fn report(&self, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
        let events = self.clone();
        move |e| match e.kind() {
            ErrorKind::Xrun => {
                events.losses.fetch_add(1, Ordering::Relaxed);
            }
            ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {}
            _ => {
                let _ = events.errors.send(error(what, e));
            }
        }
    }
}

struct Input {
    _stream: cpal::Stream,
    ring: Consumer<f32>,
    resampler: Option<InputResampler>,
    raw: Vec<f32>,
}

impl Input {
    fn open(device: &Device, events: Events) -> Result<Self, Error> {
        let device = find(
            device,
            cpal::default_host().default_input_device(),
            "Microphone",
        )?;
        let fail = |e| error("Microphone", e);
        let config = choose(
            device.default_input_config().map_err(fail)?,
            device.supported_input_configs().map_err(fail)?,
        );
        let rate = config.sample_rate();
        let (producer, ring) = RingBuffer::new((rate as f32 * CAPTURE_SECONDS) as usize);
        let on_error = events.report("Microphone");
        let stream = with_sample_type!(config.sample_format(), T => {
            let callback = capture_callback::<T>(producer, config.channels(), events.losses);
            device
                .build_input_stream(low_latency(&config), callback, on_error, None)
                .map_err(fail)
        })?;
        stream.play().map_err(fail)?;
        Ok(Self {
            _stream: stream,
            ring,
            resampler: (rate != STREAM_RATE).then(|| InputResampler::new(rate)),
            raw: Vec::new(),
        })
    }

    /// Appends everything captured since the last call.
    fn read(&mut self, out: &mut Vec<f32>) {
        self.raw.clear();
        while let Ok(sample) = self.ring.pop() {
            self.raw.push(sample);
        }
        match &mut self.resampler {
            Some(resampler) => resampler.process(&self.raw, out),
            None => out.extend_from_slice(&self.raw),
        }
    }
}

struct InputResampler {
    inner: Resampler,
    /// Output frames still owed, including the fractional part across blocks.
    pending: f64,
}

impl InputResampler {
    fn new(rate: u32) -> Self {
        Self {
            inner: Resampler::to_denoiser_rate(rate as f64, 1),
            pending: 0.0,
        }
    }

    fn process(&mut self, raw: &[f32], out: &mut Vec<f32>) {
        let start = out.len();
        self.inner.process(raw, out);
        self.pending += raw.len() as f64 / self.inner.ratio() - (out.len() - start) as f64;
    }

    /// Deliver the filter delay without the resampler's extra zero padding.
    /// The recorder still needs this block even though playback has stopped.
    fn finish(&mut self, on_block: OnBlock<'_>) -> Result<(), Error> {
        let mut tail = Vec::new();
        self.inner.flush(&mut tail);
        tail.truncate(self.pending.round() as usize);
        if !tail.is_empty() {
            let _ = on_block(&tail, &mut Playback::default(), false)?;
        }
        Ok(())
    }
}

fn capture_callback<T>(
    mut ring: Producer<f32>,
    channels: u16,
    lost: Arc<AtomicUsize>,
) -> impl FnMut(&[T], &cpal::InputCallbackInfo) + Send
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = channels as usize;
    move |data, _| {
        for frame in data.chunks_exact(channels) {
            let sum: f32 = frame.iter().map(|&s| f32::from_sample_(s)).sum();
            // A driver glitch must not reach the recurrent state of a model.
            let mono = sum / channels as f32;
            let mono = if mono.is_finite() { mono } else { 0.0 };
            if ring.push(mono).is_err() {
                lost.fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
    }
}

struct Output {
    _stream: cpal::Stream,
    ring: Producer<f32>,
    resampler: Option<Resampler>,
    converted: Vec<f32>,
}

impl Output {
    fn open(device: &Device, events: Events) -> Result<Self, Error> {
        let device = find(
            device,
            cpal::default_host().default_output_device(),
            "Output",
        )?;
        let fail = |e| error("Output", e);
        let config = choose(
            device.default_output_config().map_err(fail)?,
            device.supported_output_configs().map_err(fail)?,
        );
        let rate = config.sample_rate();
        let (ring, consumer) = RingBuffer::new(rate as usize);
        let on_error = events.report("Output");
        let stream = with_sample_type!(config.sample_format(), T => {
            let callback = playback_callback::<T>(consumer, config.channels(), rate, events.losses);
            device
                .build_output_stream(low_latency(&config), callback, on_error, None)
                .map_err(fail)
        })?;
        stream.play().map_err(fail)?;
        Ok(Self {
            _stream: stream,
            ring,
            resampler: (rate != STREAM_RATE)
                .then(|| Resampler::new(STREAM_RATE as f64, rate as f64, 1)),
            converted: Vec::new(),
        })
    }

    fn write(&mut self, samples: &[f32], losses: &AtomicUsize) {
        let samples = match &mut self.resampler {
            Some(resampler) => {
                self.converted.clear();
                resampler.process(samples, &mut self.converted);
                &self.converted
            }
            None => samples,
        };
        queue_playback(&mut self.ring, samples, losses);
    }
}

fn queue_playback(ring: &mut Producer<f32>, samples: &[f32], losses: &AtomicUsize) {
    let (_, discarded) = ring.push_partial_slice(samples);
    if !discarded.is_empty() {
        losses.fetch_add(1, Ordering::Relaxed);
    }
}

fn playback_sample<T: SizedSample + FromSample<f32>>(sample: f32) -> T {
    let maximum = if T::FORMAT == SampleFormat::I24 {
        8_388_607.0 / 8_388_608.0
    } else {
        1.0
    };
    T::from_sample_(sample.clamp(-1.0, maximum))
}

fn playback_callback<T>(
    mut ring: Consumer<f32>,
    channels: u16,
    rate: u32,
    losses: Arc<AtomicUsize>,
) -> impl FnMut(&mut [T], &cpal::OutputCallbackInfo) + Send
where
    T: SizedSample + FromSample<f32>,
{
    let channels = channels as usize;
    let ahead = (rate as f32 * PLAY_AHEAD_SECONDS) as usize;
    let max = (rate as f32 * PLAY_MAX_SECONDS) as usize;
    let mut playing = false;
    move |data, _| {
        let needed = data.len() / channels;
        let queued = ring.slots();
        if queued > max + needed {
            // The two sound cards drift apart. Drop the excess instead of adding delay.
            losses.fetch_add(1, Ordering::Relaxed);
            for _ in 0..queued - ahead - needed {
                let _ = ring.pop();
            }
        }
        playing |= queued >= ahead + needed;
        for frame in data.chunks_exact_mut(channels) {
            let sample = if playing { ring.pop().ok() } else { None };
            playing &= sample.is_some();
            // Clip here, because monitoring is the only path without a file format.
            frame.fill(playback_sample::<T>(sample.unwrap_or(0.0)));
        }
    }
}

fn list(devices: impl Iterator<Item = cpal::Device>) -> Vec<Device> {
    devices
        .filter_map(|d| {
            Some(Device {
                id: Some(d.id().ok()?.to_string()),
                name: d.to_string(),
            })
        })
        // They have their own controls, and a wrong pick would feed back.
        .filter(|d| !d.id.as_deref().is_some_and(is_cable))
        .collect()
}

impl LiveHost for CpalHost {
    fn devices(&self) -> Result<Devices, Error> {
        #[cfg(target_os = "linux")]
        crate::ensure_cookie();
        let host = cpal::default_host();
        let fail = |e| error("Sound devices", e);
        Ok(Devices {
            inputs: list(host.input_devices().map_err(fail)?),
            outputs: list(host.output_devices().map_err(fail)?),
        })
    }

    fn capture(&self, input: &Device, output: &Device, on_block: OnBlock<'_>) -> Result<(), Error> {
        #[cfg(target_os = "linux")]
        crate::ensure_cookie();
        let (sender, errors) = mpsc::channel();
        let input = input.clone();
        let events = Events {
            errors: sender,
            losses: Arc::default(),
        };
        let input_events = events.clone();
        let mut source = start_stream("Microphone", START_TIMEOUT, move || {
            Input::open(&input, input_events)
        })?;
        let (mut listen, mut cable) = (None, None);
        let (mut block, mut play) = (Vec::new(), Playback::default());
        loop {
            if let Ok(error) = errors.try_recv() {
                return Err(error);
            }
            block.clear();
            play.listen.clear();
            play.cable.clear();
            source.read(&mut block);
            let lost = events.losses.swap(0, Ordering::Relaxed) != 0;
            if on_block(&block, &mut play, lost)?.is_break() {
                if let Some(resampler) = &mut source.resampler {
                    resampler.finish(on_block)?;
                }
                return Ok(());
            }
            // Empty blocks are common even with LISTEN on. Only a control
            // transition should discard the monitor stream and its prebuffer.
            if play.reset_listen {
                listen = None;
            }
            play_on(&mut listen, output, &play.listen, &events)?;
            match &play.cable_to {
                Some(to) => play_on(&mut cable, to, &play.cable, &events)?,
                None => cable = None,
            }
            if block.is_empty() {
                std::thread::sleep(POLL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_startup_times_out_and_discards_the_late_stream() {
        let (resume, wait) = mpsc::channel();
        let (stream, closed) = mpsc::channel::<()>();
        let err = start_stream("Microphone", Duration::from_millis(10), move || {
            wait.recv().unwrap();
            Ok(stream)
        })
        .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        resume.send(()).unwrap();
        assert_eq!(
            closed.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn stop_delivers_buffered_microphone_samples_once() {
        let mut resampler = InputResampler::new(44_100);
        let mut take = Vec::new();
        for chunk in [0.5; 441].chunks(100) {
            resampler.process(chunk, &mut take);
        }
        assert!(take.len() < 480);
        let mut calls = 0;
        let mut record = |tail: &[f32], _: &mut Playback, _: bool| {
            calls += 1;
            take.extend_from_slice(tail);
            Ok(std::ops::ControlFlow::Break(()))
        };
        resampler.finish(&mut record).unwrap();
        resampler.finish(&mut record).unwrap();
        InputResampler::new(44_100).finish(&mut record).unwrap();
        assert_eq!(calls, 1);
        assert_eq!(take.len(), 480);
        assert!(take[479] > 0.4);
    }

    #[test]
    fn i24_playback_saturates_at_positive_full_scale() {
        assert_eq!(
            playback_sample::<cpal::I24>(2.0),
            cpal::I24::new(8_388_607).unwrap()
        );
        assert_eq!(
            playback_sample::<cpal::I24>(-2.0),
            cpal::I24::new(-8_388_608).unwrap()
        );
    }

    #[test]
    fn xruns_and_playback_drops_are_counted_without_stopping() {
        let (sender, errors) = mpsc::channel();
        let events = Events {
            errors: sender,
            losses: Arc::default(),
        };
        let mut report = events.report("Microphone");
        report(cpal::Error::new(ErrorKind::Xrun));
        report(cpal::Error::new(ErrorKind::DeviceChanged));
        assert!(errors.try_recv().is_err());
        assert_eq!(events.losses.load(Ordering::Relaxed), 1);

        let (mut ring, consumer) = RingBuffer::new(20);
        queue_playback(&mut ring, &[0.5; 21], &events.losses);
        assert_eq!(events.losses.load(Ordering::Relaxed), 2);
        let mut play = playback_callback::<f32>(consumer, 1, 100, events.losses.clone());
        let now = cpal::StreamInstant::new(0, 0);
        let info = cpal::OutputCallbackInfo::new(cpal::OutputStreamTimestamp {
            callback: now,
            playback: now,
        });
        let mut output = [0.0; 2];
        play(&mut output, &info);
        assert_eq!(output, [0.5; 2]);
        assert_eq!(events.losses.load(Ordering::Relaxed), 3);
        report(cpal::Error::new(ErrorKind::StreamInvalidated));
        assert!(errors.try_recv().is_ok());
    }

    #[test]
    fn capture_downmixes_and_reports_lost_audio() {
        let (producer, mut ring) = RingBuffer::new(2);
        let lost = Arc::new(AtomicUsize::new(0));
        let mix = |frame: [f32; 2]| (frame[0] + frame[1]) / 2.0;
        let mut callback = capture_callback::<f32>(producer, 2, Arc::clone(&lost));
        let info = || {
            let now = cpal::StreamInstant::new(0, 0);
            cpal::InputCallbackInfo::new(cpal::InputStreamTimestamp {
                callback: now,
                capture: now,
            })
        };
        callback(&[0.2, 0.4, f32::NAN, 0.0], &info());
        assert_eq!(ring.pop(), Ok(mix([0.2, 0.4])));
        assert_eq!(ring.pop(), Ok(0.0));
        assert_eq!(lost.load(Ordering::Relaxed), 0);
        callback(&[0.0; 6], &info());
        assert_eq!(lost.load(Ordering::Relaxed), 1);
    }
}
