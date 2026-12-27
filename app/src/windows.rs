//! WASAPI routes through an installed virtual cable such as VB-Cable.
use crate::{
    aec::EchoCanceller,
    audio::{peak, Feedback, Kind, MonitorTarget, Node, Stop, VirtualDevice},
    cables::{self, CableEnd, Pair},
    dsp::Pipeline,
    lang::tr,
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

pub struct EchoSettings {
    pub enabled: bool,
    pub sink: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CableStatus {
    pub outgoing: Option<String>,
    pub incoming: Option<String>,
}

struct Endpoint {
    device: Device,
    node: Node,
    cable: Option<CableEnd>,
}

fn endpoints() -> Result<Vec<Endpoint>> {
    let mut list = Vec::new();
    for device in cpal::default_host().devices()? {
        let (Ok(id), Ok(desc)) = (device.id(), device.description()) else {
            continue;
        };
        let input = device.supports_input();
        let cable = cables::classify(desc.driver(), desc.name(), input);
        let node = Node {
            name: id.to_string(),
            label: desc.name().to_owned(),
            input,
            virtual_node: cable.is_some(),
            monitor: false,
        };
        list.push(Endpoint {
            device,
            node,
            cable,
        });
    }
    Ok(list)
}

fn ends(list: &[Endpoint]) -> Vec<CableEnd> {
    list.iter().filter_map(|endpoint| endpoint.cable).collect()
}

pub fn cable_status() -> Result<CableStatus> {
    let list = endpoints()?;
    let ends = ends(&list);
    let outgoing = cables::pick_outgoing(&ends);
    let incoming = cables::pick_incoming(&ends, outgoing);
    Ok(CableStatus {
        outgoing: outgoing.and_then(|pair| user_label(&list, pair, true)),
        incoming: incoming.and_then(|pair| user_label(&list, pair, false)),
    })
}

fn user_label(list: &[Endpoint], pair: Pair, capture: bool) -> Option<String> {
    list.iter()
        .find(|endpoint| {
            endpoint
                .cable
                .is_some_and(|end| end.pair == pair && end.capture == capture)
        })
        .map(|endpoint| endpoint.node.label.clone())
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
    if let Some(id) = selected {
        let endpoint = list
            .iter()
            .find(|e| e.node.input == input && e.node.name == id)
            .context(missing)?;
        ensure!(endpoint.cable.is_none(), tr("cable_loop"));
        return Ok(&endpoint.device);
    }
    let host = cpal::default_host();
    let default = if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    };
    if let Some(device) = default {
        if let Ok(id) = device.id() {
            let id = id.to_string();
            if let Some(endpoint) = list
                .iter()
                .find(|e| e.node.input == input && e.node.name == id && e.cable.is_none())
            {
                return Ok(&endpoint.device);
            }
        }
    }
    // VB-Cable often becomes the Windows default after setup. Keep using a
    // physical jack so install-and-use still captures the real microphone.
    list.iter()
        .find(|e| e.node.input == input && e.cable.is_none())
        .map(|e| &e.device)
        .context(missing)
}

fn cable_device(list: &[Endpoint], pair: Pair, capture: bool) -> Result<&Device> {
    list.iter()
        .find(|endpoint| {
            endpoint
                .cable
                .is_some_and(|end| end.pair == pair && end.capture == capture)
        })
        .map(|endpoint| &endpoint.device)
        .with_context(|| tr("cable_missing").to_owned())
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

type EchoReference = (Consumer<f32>, EchoCanceller, Option<Resampler>);

struct Route {
    _capture: Stream,
    _playback: Option<Stream>,
    _loopback: Option<Stream>,
    input: Consumer<f32>,
    output: Option<Producer<f32>>,
    pipeline: Pipeline,
    mic_to_aec: Option<Resampler>,
    converter: Option<Resampler>,
    echo: Option<EchoReference>,
    block: [f32; 2048],
    mic48: Vec<f32>,
    far: Vec<f32>,
    cancelled: Vec<f32>,
    clean: Vec<f32>,
    converted: Vec<f32>,
}

impl Route {
    fn open(
        input: &Device,
        output: Option<&Device>,
        model: &str,
        slot: usize,
        echo: Option<&Device>,
        feedback: Arc<Feedback>,
        stop: Stop,
    ) -> Result<Self> {
        let config = input.default_input_config()?;
        let rate = config.sample_rate();
        let (loopback, echo) = if let Some(device) = echo {
            match open_reference(device, feedback.clone(), stop.clone()) {
                Ok((stream, reference)) => (Some(stream), Some(reference)),
                Err(e) => {
                    feedback.report_error(format!("{}: {e:#}", tr("aec_error")));
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        // Pipeline always emits 48 kHz. AEC also runs at 48 kHz, so resample
        // the microphone before cancellation when the capture rate differs.
        let pipeline = Pipeline::new(model, if echo.is_some() { 48000 } else { rate })?;
        let mic_to_aec =
            (echo.is_some() && rate != 48000).then(|| Resampler::new(rate as f64, 48000., 1));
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
            let stream = stream!(
                playback,
                device,
                config,
                rx,
                feedback.clone(),
                stop.clone(),
                slot
            )?;
            stream.play()?;
            Some(stream)
        } else {
            None
        };
        capture.play()?;
        Ok(Self {
            _capture: capture,
            _playback: playback,
            _loopback: loopback,
            input: rx,
            output: output_queue,
            pipeline,
            mic_to_aec,
            converter,
            echo,
            block: [0.; 2048],
            mic48: Vec::new(),
            far: Vec::new(),
            cancelled: Vec::new(),
            clean: Vec::new(),
            converted: Vec::new(),
        })
    }

    fn process(&mut self, feedback: &Feedback) -> Result<Option<f32>> {
        let (block, _) = self.input.pop_partial_slice(&mut self.block);
        if block.is_empty() {
            return Ok(None);
        }
        let denoised = if let Some((reference, aec, converter)) = &mut self.echo {
            self.far.clear();
            let mut scratch = [0.; 2048];
            loop {
                let (chunk, _) = reference.pop_partial_slice(&mut scratch);
                if chunk.is_empty() {
                    break;
                }
                if let Some(converter) = converter {
                    converter.process(chunk, &mut self.far);
                } else {
                    self.far.extend_from_slice(chunk);
                }
            }
            self.mic48.clear();
            if let Some(resample) = &mut self.mic_to_aec {
                resample.process(block, &mut self.mic48);
            } else {
                self.mic48.extend_from_slice(block);
            }
            aec.process(&self.mic48, Some(&self.far), &mut self.cancelled);
            if self.cancelled.is_empty() {
                return Ok(None);
            }
            self.cancelled.as_slice()
        } else {
            block
        };
        self.clean.clear();
        self.pipeline.push(denoised, false, &mut self.clean)?;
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

fn open_reference(
    device: &Device,
    feedback: Arc<Feedback>,
    stop: Stop,
) -> Result<(Stream, EchoReference)> {
    // WASAPI loopback: CPAL enables LOOPBACK when an output device is opened
    // as an input stream. Render endpoints do not expose an input config.
    ensure!(
        device.supports_output(),
        "echo reference must be a playback device"
    );
    let config = device.default_output_config()?;
    let rate = config.sample_rate();
    let (tx, rx) = RingBuffer::new(rate as usize / 5);
    let stream = stream!(capture, device, config, tx, feedback, stop)?;
    stream.play()?;
    let converter = (rate != 48000).then(|| Resampler::new(rate as f64, 48000., 1));
    Ok((stream, (rx, EchoCanceller::new()?, converter)))
}

pub fn live(
    input: Option<String>,
    devices: Vec<VirtualDevice>,
    model: &str,
    echo: EchoSettings,
    stop: Stop,
    feedback: Arc<Feedback>,
) -> Result<()> {
    ensure!(!devices.is_empty(), tr("empty"));
    let list = endpoints()?;
    let ends = ends(&list);
    let outgoing = cables::pick_outgoing(&ends);
    let incoming = cables::pick_incoming(&ends, outgoing);
    if devices
        .iter()
        .any(|device| matches!(device.kind, Kind::Mic))
        && outgoing.is_none()
    {
        bail!("{}", tr("no_cable"));
    }
    let mut routes = Vec::new();
    for device in devices {
        let (source, target, mic_route) = match device.kind {
            Kind::Mic => {
                let pair = outgoing.context(tr("no_cable"))?;
                (
                    physical(&list, true, input.clone())?,
                    Some(cable_device(&list, pair, false)?),
                    true,
                )
            }
            Kind::Sink(monitor) => {
                let pair = incoming.context(tr("cable_missing"))?;
                let target = match monitor {
                    MonitorTarget::Off => None,
                    MonitorTarget::SystemDefault => Some(physical(&list, false, None)?),
                    MonitorTarget::Device(id) => Some(physical(&list, false, Some(id))?),
                };
                (cable_device(&list, pair, true)?, target, false)
            }
        };
        let reference = if mic_route && echo.enabled {
            match physical(&list, false, echo.sink.clone().filter(|id| !id.is_empty())) {
                Ok(device) => Some(device),
                Err(e) => {
                    feedback.report_error(format!("{}: {e:#}", tr("aec_error")));
                    None
                }
            }
        } else {
            None
        };
        routes.push(
            Route::open(
                source,
                target,
                model,
                device.slot - 1,
                reference,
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
