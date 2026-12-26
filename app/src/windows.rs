//! WASAPI routes for the two installed Steam virtual cables.
use crate::{
    audio::{peak, Feedback, Kind, MonitorTarget, Node, Stop, VirtualDevice},
    dsp::Pipeline,
    lang::tr,
    steam::{self, MIC, SPEAKERS},
};
use anyhow::{bail, ensure, Context, Result};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
};
use nnnoiseless::Resampler;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    sync::{atomic::Ordering, Arc},
    thread,
    time::Duration,
};

struct Endpoint {
    device: Device,
    node: Node,
    cable: Option<&'static str>,
}

fn endpoints() -> Result<Vec<Endpoint>> {
    let mut list = Vec::new();
    for device in cpal::default_host().devices()? {
        let (Ok(id), Ok(desc)) = (device.id(), device.description()) else {
            continue;
        };
        let cable = steam::identify(desc.driver(), desc.name());
        let node = Node {
            name: id.to_string(),
            label: desc.name().to_owned(),
            input: device.supports_input(),
            virtual_node: cable.is_some(),
        };
        list.push(Endpoint {
            device,
            node,
            cable,
        });
    }
    Ok(list)
}

pub fn enumerate() -> Result<Vec<Node>> {
    Ok(endpoints()?
        .into_iter()
        .filter(|e| e.cable.is_none())
        .map(|e| e.node)
        .collect())
}

// Resolve even the system default to a concrete endpoint so a later default
// change cannot redirect a live stream into its own virtual cable.
fn physical(list: &[Endpoint], input: bool, selected: Option<String>) -> Result<&Device> {
    let missing = tr(if input { "no_input" } else { "no_output" });
    let id = match selected {
        Some(id) => id,
        None => {
            let host = cpal::default_host();
            let default = if input {
                host.default_input_device()
            } else {
                host.default_output_device()
            };
            default.context(missing)?.id()?.to_string()
        }
    };
    let endpoint = list
        .iter()
        .find(|e| e.node.input == input && e.node.name == id)
        .context(missing)?;
    ensure!(endpoint.cable.is_none(), tr("steam_loop"));
    Ok(&endpoint.device)
}

fn cable<'a>(list: &'a [Endpoint], name: &str, input: bool) -> Result<&'a Device> {
    let find = |direction| {
        list.iter()
            .find(|e| e.cable == Some(name) && e.node.input == direction)
    };
    ensure!(find(!input).is_some(), "{}: {name}", tr("steam_missing"));
    find(input)
        .map(|e| &e.device)
        .with_context(|| format!("{}: {name}", tr("steam_missing")))
}

fn errors(feedback: Arc<Feedback>, stop: Stop) -> impl FnMut(cpal::Error) {
    move |error| {
        if error.kind() != cpal::ErrorKind::Xrun {
            feedback.report_error(format!("{}: {error}", tr("audio")));
            stop.store(true, Ordering::Release);
        }
    }
}

// Only the worker runs inference. WASAPI callbacks use bounded mono queues.
fn capture<T: SizedSample>(
    device: &Device,
    config: &SupportedStreamConfig,
    mut queue: Producer<f32>,
    feedback: Arc<Feedback>,
    stop: Stop,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = config.channels() as usize;
    let report = errors(feedback.clone(), stop);
    Ok(device.build_input_stream(
        config.config(),
        move |data: &[T], _| {
            for frame in data.chunks_exact(channels) {
                let mono =
                    frame.iter().map(|&x| f32::from_sample_(x)).sum::<f32>() / channels as f32;
                if queue
                    .push(if mono.is_finite() { mono } else { 0. })
                    .is_err()
                {
                    feedback.overloaded.store(true, Ordering::Relaxed);
                    break;
                }
            }
        },
        report,
        None,
    )?)
}

fn playback<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: &SupportedStreamConfig,
    mut queue: Consumer<f32>,
    feedback: Arc<Feedback>,
    stop: Stop,
    slot: usize,
) -> Result<Stream> {
    let channels = config.channels() as usize;
    let ahead = config.sample_rate() as usize / 100;
    // A full-scale positive I24 sample is one step below 1.0.
    let maximum = if T::FORMAT == SampleFormat::I24 {
        8_388_607. / 8_388_608.
    } else {
        1.
    };
    let mut playing = false;
    let report = errors(feedback.clone(), stop);
    Ok(device.build_output_stream(
        config.config(),
        move |data: &mut [T], _| {
            let needed = data.len() / channels;
            let available = queue.slots();
            if available > needed + 5 * ahead {
                for _ in 0..available - needed - ahead {
                    let _ = queue.pop();
                }
            }
            playing |= available >= needed + ahead;
            if playing && available > 0 {
                feedback.mark_active(slot);
            }
            for frame in data.chunks_exact_mut(channels) {
                let sample = if playing { queue.pop().ok() } else { None };
                playing = sample.is_some();
                frame.fill(T::from_sample_(sample.unwrap_or(0.).clamp(-1., maximum)));
            }
        },
        report,
        None,
    )?)
}

macro_rules! stream {
    ($function:ident, $device:expr, $config:ident, $($arg:expr),+) => {
        match $config.sample_format() {
            SampleFormat::F32 => $function::<f32>($device, &$config, $($arg),+),
            SampleFormat::I16 => $function::<i16>($device, &$config, $($arg),+),
            SampleFormat::F64 => $function::<f64>($device, &$config, $($arg),+),
            SampleFormat::U8 => $function::<u8>($device, &$config, $($arg),+),
            SampleFormat::I24 => $function::<cpal::I24>($device, &$config, $($arg),+),
            SampleFormat::I32 => $function::<i32>($device, &$config, $($arg),+),
            other => bail!("{}: {other}", tr("format")),
        }
    }
}

struct Route {
    _capture: Stream,
    _playback: Option<Stream>,
    input: Consumer<f32>,
    output: Option<Producer<f32>>,
    pipeline: Pipeline,
    converter: Option<Resampler>,
    block: [f32; 2048],
    clean: Vec<f32>,
    converted: Vec<f32>,
}

impl Route {
    fn open(
        input: &Device,
        output: Option<&Device>,
        model: &str,
        slot: usize,
        feedback: Arc<Feedback>,
        stop: Stop,
    ) -> Result<Self> {
        let config = input.default_input_config()?;
        let rate = config.sample_rate();
        let pipeline = Pipeline::new(model, rate)?;
        let (tx, rx) = RingBuffer::new(rate as usize / 5);
        let capture = stream!(capture, input, config, tx, feedback.clone(), stop.clone())?;
        let mut converter = None;
        let mut output_queue = None;
        let playback = if let Some(device) = output {
            let config = device.default_output_config()?;
            let rate = config.sample_rate();
            if rate != 48000 {
                converter = Some(Resampler::new(48000., rate as f64, 1));
            }
            let (tx, rx) = RingBuffer::new(rate as usize / 5);
            output_queue = Some(tx);
            let stream = stream!(playback, device, config, rx, feedback, stop, slot)?;
            stream.play()?;
            Some(stream)
        } else {
            None
        };
        capture.play()?;
        Ok(Self {
            _capture: capture,
            _playback: playback,
            input: rx,
            output: output_queue,
            pipeline,
            converter,
            block: [0.; 2048],
            clean: Vec::new(),
            converted: Vec::new(),
        })
    }

    fn process(&mut self, feedback: &Feedback) -> Result<Option<f32>> {
        let (block, _) = self.input.pop_partial_slice(&mut self.block);
        if block.is_empty() {
            return Ok(None);
        }
        self.clean.clear();
        self.pipeline.push(block, false, &mut self.clean)?;
        if self.clean.is_empty() {
            return Ok(None);
        }
        if self.pipeline.apply_gain(&mut self.clean, feedback.gain()) {
            feedback.mark_limited();
        }
        if let Some(output) = &mut self.output {
            let samples = if let Some(converter) = &mut self.converter {
                self.converted.clear();
                converter.process(&self.clean, &mut self.converted);
                &self.converted
            } else {
                &self.clean
            };
            let (_, remainder) = output.push_partial_slice(samples);
            if !remainder.is_empty() {
                feedback.overloaded.store(true, Ordering::Relaxed);
            }
        }
        Ok(Some(peak(&self.clean)))
    }
}

pub fn live(
    input: Option<String>,
    devices: Vec<VirtualDevice>,
    model: &str,
    stop: Stop,
    feedback: Arc<Feedback>,
) -> Result<()> {
    ensure!(!devices.is_empty(), tr("empty"));
    let list = endpoints()?;
    let mut routes = Vec::new();
    for device in devices {
        let (source, target) = match device.kind {
            Kind::Mic => (
                physical(&list, true, input.clone())?,
                Some(cable(&list, MIC, false)?),
            ),
            Kind::Sink(monitor) => {
                let target = match monitor {
                    MonitorTarget::Off => None,
                    MonitorTarget::SystemDefault => Some(physical(&list, false, None)?),
                    MonitorTarget::Device(id) => Some(physical(&list, false, Some(id))?),
                };
                (cable(&list, SPEAKERS, true)?, target)
            }
        };
        routes.push(
            Route::open(
                source,
                target,
                model,
                device.slot - 1,
                feedback.clone(),
                stop.clone(),
            )
            .context(device.name)?,
        );
    }
    while !stop.load(Ordering::Acquire) {
        for (i, route) in routes.iter_mut().enumerate() {
            if let Some(level) = route.process(&feedback)? {
                if i == 0 {
                    feedback.record_level(level);
                }
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}
