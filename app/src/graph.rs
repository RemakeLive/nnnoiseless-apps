use crate::{
    aec::EchoCanceller,
    devices::{trace_enabled, AudioQueue, Fade, Feedback, Node, QueueStats, Session, Stop},
    dsp::Pipeline,
    lang::tr,
    processor::Processor,
    Audio,
};
use anyhow::{bail, ensure, Context, Result};
use pipewire as pw;
use pw::{
    properties::properties,
    proxy::ProxyT,
    spa,
    stream::{Stream, StreamBox, StreamFlags, StreamListener, StreamState},
};
use spa::{
    pod::{serialize::PodSerializer, Object, Pod, Value},
    utils::Direction,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

const NAME: &str = "denoise-tray.source";
const SINK: &str = "denoise-tray.sink";
const PORTS: &str = "{ mode = dsp monitor = false position = preserve }";
const LIVE_LATENCY: &str = "480/48000";
// Use a larger graph quantum for duplex verification.
const TEST_LATENCY: &str = "2048/48000";
const PERIOD: Duration = Duration::from_millis(2);
// Test only. Identify the first payload sample even if the recorder got
// multiple quanta of silence during graph negotiation.
const SYNC: [f32; 12] = [
    0.04, -0.04, -0.04, 0.04, -0.04, 0.04, 0.04, 0.04, -0.04, -0.04, -0.04, 0.04,
];

fn connect(stream: &Stream, direction: Direction, flags: StreamFlags) -> Result<()> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(48000);
    info.set_channels(1);
    let mut positions = [0; spa::param::audio::MAX_CHANNELS];
    positions[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(positions);
    let bytes = PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .map_err(|_| anyhow::anyhow!(tr("serialize")))?
    .0
    .into_inner();

    stream.connect(
        direction,
        None,
        flags | StreamFlags::MAP_BUFFERS,
        &mut [Pod::from_bytes(&bytes).context(tr("invalid"))?],
    )?;
    Ok(())
}
fn trace_state<T>(s: &Stream, _: &mut T, old: StreamState, new: StreamState) {
    if trace_enabled() {
        eprintln!(
            "PipeWire {} node={} {old:?} -> {new:?}",
            s.name(),
            s.node_id()
        );
    }
}

fn check(s: &Stream) -> Result<()> {
    match s.state() {
        StreamState::Error(e) => bail!("{}: {e}", tr("stream")),
        StreamState::Unconnected => bail!(tr("disconnected")),
        _ => Ok(()),
    }
}

#[derive(Default)]
struct Playback {
    queue: VecDeque<f32>,
    clock: usize,
    quantum: usize,
    started: bool,
    drained: bool,
    gaps: usize,
    live: bool,
    skip: usize,
    fade: Fade,
}
impl Playback {
    const FADE: usize = 48; // 1 ms at 48 kHz

    fn prime_frames(&self) -> usize {
        self.quantum * 2 + 512
    }

    fn connect_live(&mut self, backlog: usize) {
        if !self.live {
            self.live = true;
            self.skip = backlog;
        }
    }

    fn push_live(&mut self, samples: &[f32]) {
        self.live = true;
        let skip = self.skip.min(samples.len());
        self.skip -= skip;
        self.queue.extend(&samples[skip..]);
        self.trim_live();
    }

    fn trim_live(&mut self) {
        // A denoiser hop can straddle the start threshold. Keep room for
        // bursts and scheduling jitter instead of cutting the next syllable.
        let limit = if self.quantum == 0 {
            12000 // Allow 250 ms until the first render tells us the quantum.
        } else {
            (self.prime_frames() * 2).max(2048)
        };
        if self.queue.len() > limit {
            let excess = self.queue.len() - limit + Self::FADE;
            self.queue.drain(..excess);
            if self.started {
                self.fade.discontinuity(Self::FADE);
            }
        }
    }

    fn render(&mut self, bytes: &mut [u8]) {
        self.quantum = bytes.len() / 4;
        if self.quantum == 0 {
            return;
        }
        if self.live {
            self.trim_live(); // A smaller negotiated quantum reduces the limit.
        }
        self.clock += self.quantum;
        // Prime on two quanta plus margin so a slow scheduling period right
        // after start does not immediately re-underrun the stream.
        if !self.started && (self.queue.len() >= self.prime_frames() || self.drained) {
            self.started = true;
            if self.live && self.gaps > 0 {
                self.fade.discontinuity(Self::FADE);
            }
        }
        if self.started && self.queue.len() < self.quantum && !self.drained {
            self.gaps += 1;
            self.started = false;
            if self.live {
                self.fade.discontinuity(Self::FADE);
            }
        }
        for frame in bytes.as_chunks_mut::<4>().0 {
            let x = if self.started {
                self.queue.pop_front().unwrap_or_default()
            } else {
                0.
            };
            frame.copy_from_slice(&self.fade.process(x).to_le_bytes());
        }
    }
}

#[derive(Default)]
struct Recording {
    data: Vec<f32>,
    offset: Option<usize>,
    received: Option<Instant>,
}
impl Recording {
    fn append(&mut self, bytes: &[u8]) {
        self.append_samples(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b)),
        );
    }
    fn append_samples(&mut self, samples: impl Iterator<Item = f32>) {
        let from = self.data.len().saturating_sub(SYNC.len());
        self.data.extend(samples);
        if self.offset.is_none() {
            if let Some(i) = self.data[from..]
                .windows(SYNC.len())
                .position(|s| s.iter().zip(SYNC).all(|(a, b)| a * b > 0.000001))
            {
                self.offset = Some(from + i + SYNC.len());
                self.received = Some(Instant::now());
            }
        }
    }
}

// Listeners run on the main loop. Drop the listener before its stream.
struct Endpoint<'a, T> {
    _listener: StreamListener<Rc<RefCell<T>>>,
    stream: StreamBox<'a>,
    data: Rc<RefCell<T>>,
}

fn write_audio(s: &Stream, render: impl FnOnce(&mut [u8])) {
    let Some(mut buf) = s.dequeue_buffer() else {
        return;
    };
    let requested = buf.requested() as usize;
    let Some(data) = buf.datas_mut().first_mut() else {
        return;
    };
    let Some(bytes) = data.data() else { return };
    let n = (if requested == 0 { 480 } else { requested }).min(bytes.len() / 4);
    render(&mut bytes[..4 * n]);
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = 4;
    *chunk.size_mut() = (4 * n) as u32;
}
fn read_audio(s: &Stream, append: impl FnMut(&[u8])) {
    let Some(mut buf) = s.dequeue_buffer() else {
        return;
    };
    let Some(d) = buf.datas_mut().first_mut() else {
        return;
    };
    let chunk = d.chunk();
    let offset = chunk.offset() as usize;
    let size = chunk.size() as usize;
    let flags = chunk.flags().bits() as u32;
    if let Some(bytes) = d.data() {
        read_chunk(bytes, offset, size, flags, append);
    }
}

// SPA offsets wrap modulo maxsize. Deliver complete mono F32 frames, even
// when a sample crosses the end of the mapping, without allocating a copy.
fn read_chunk(bytes: &[u8], offset: usize, size: usize, flags: u32, mut append: impl FnMut(&[u8])) {
    let size = size.min(bytes.len()) / 4 * 4;
    if size == 0 {
        return;
    }
    if flags & (spa::sys::SPA_CHUNK_FLAG_EMPTY | spa::sys::SPA_CHUNK_FLAG_CORRUPTED) != 0 {
        // Preserve the clock but never feed stale or damaged bytes to a model.
        const SILENCE: [u8; 4096] = [0; 4096];
        for chunk in bytes[..size].chunks(SILENCE.len()) {
            append(&SILENCE[..chunk.len()]);
        }
        return;
    }
    let tail = &bytes[offset % bytes.len()..];
    let first = size.min(tail.len()) / 4 * 4;
    if first > 0 {
        append(&tail[..first]);
    }
    if size > first {
        let mut head = &bytes[..size - tail.len()];
        let split = tail.len() - first;
        if split > 0 {
            let mut sample = [0; 4];
            sample[..split].copy_from_slice(&tail[first..]);
            sample[split..].copy_from_slice(&head[..4 - split]);
            append(&sample);
            head = &head[4 - split..];
        }
        if !head.is_empty() {
            append(head);
        }
    }
}
fn playback(stream: StreamBox<'_>) -> Result<Endpoint<'_, Playback>> {
    let play = Rc::new(RefCell::new(Playback::default()));
    let listener = stream
        .add_local_listener_with_user_data(play.clone())
        .state_changed(|s, data, old, new| {
            if new != StreamState::Streaming && data.borrow().live {
                // Don't replay speech from before a client disconnected.
                *data.borrow_mut() = Playback::default();
            }
            trace_state(s, data, old, new);
        })
        .process(|s, state| {
            write_audio(s, |bytes| state.borrow_mut().render(bytes));
        })
        .register()?;
    connect(&stream, Direction::Output, StreamFlags::empty())?;
    Ok(Endpoint {
        _listener: listener,
        stream,
        data: play,
    })
}

fn capture<'a, T: Default + 'static>(
    stream: StreamBox<'a>,
    append: fn(&mut T, &[u8]),
) -> Result<Endpoint<'a, T>> {
    let data = Rc::new(RefCell::new(T::default()));
    let listener = stream
        .add_local_listener_with_user_data(data.clone())
        .state_changed(trace_state)
        .process(move |s, r| {
            read_audio(s, |bytes| append(&mut r.borrow_mut(), bytes));
        })
        .register()?;
    connect(&stream, Direction::Input, StreamFlags::empty())?;
    Ok(Endpoint {
        _listener: listener,
        stream,
        data,
    })
}

fn microphone<'a>(core: &'a pw::core::Core, latency: &str) -> Result<Endpoint<'a, Playback>> {
    named_microphone(core, latency, NAME, "Denoised Microphone")
}

fn named_microphone<'a>(
    core: &'a pw::core::Core,
    latency: &str,
    name: &str,
    description: &str,
) -> Result<Endpoint<'a, Playback>> {
    let source = StreamBox::new(
        core,
        description,
        properties! {
            "media.type"=>"Audio","media.category"=>"Capture","media.role"=>"Communication",
            "media.class"=>"Audio/Source","node.name"=>name,"node.description"=>description,
            "node.virtual"=>"true","node.latency"=>latency,"node.link-group"=>"denoise-tray-in","audio.channels"=>"1","audio.position"=>"[ MONO ]",
            "priority.session"=>"1","adapter.auto-port-config"=>PORTS
        },
    )?;
    playback(source)
}

fn sink<'a>(core: &'a pw::core::Core, latency: &str) -> Result<Endpoint<'a, Vec<f32>>> {
    named_sink(core, latency, SINK, "Denoised Output")
}

fn named_sink<'a>(
    core: &'a pw::core::Core,
    latency: &str,
    name: &str,
    description: &str,
) -> Result<Endpoint<'a, Vec<f32>>> {
    let stream = StreamBox::new(
        core,
        description,
        properties! {
            "media.type"=>"Audio","media.category"=>"Playback","media.class"=>"Audio/Sink",
            "node.name"=>name,"node.description"=>description,"node.virtual"=>"true",
            "node.latency"=>latency,"node.link-group"=>"denoise-tray-out","audio.channels"=>"1","audio.position"=>"[ MONO ]",
            "priority.session"=>"1","adapter.auto-port-config"=>PORTS
        },
    )?;
    capture(stream, decode)
}

fn decode(samples: &mut Vec<f32>, bytes: &[u8]) {
    samples.extend(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b)),
    )
}

#[derive(Default)]
struct HardwareData {
    audio: AudioQueue,
    decoded: Vec<f32>,
    configured: bool,
    invalid: bool,
}

// Keep the proxy alive from the create request through server removal.
// The registry may take several loop iterations to announce a new link.
struct DirectLink {
    _listener: pw::proxy::ProxyListener,
    _link: pw::link::Link,
    removed: Rc<Cell<bool>>,
    error: Rc<RefCell<Option<String>>>,
}

impl DirectLink {
    fn new(core: &pw::core::Core, from: u32, to: u32) -> Result<Self> {
        if trace_enabled() {
            eprintln!("PipeWire direct link {from} -> {to}");
        }
        let link = link(core, from, to)?;
        let removed = Rc::new(Cell::new(false));
        let flag = removed.clone();
        let error = Rc::new(RefCell::new(None));
        let failure = error.clone();
        let listener = link
            .upcast_ref()
            .add_listener_local()
            .removed(move || flag.set(true))
            .error(move |_, _, message| *failure.borrow_mut() = Some(message.to_owned()))
            .register();
        Ok(Self {
            _listener: listener,
            _link: link,
            removed,
            error,
        })
    }
}

struct Hardware<'a> {
    links: BTreeMap<(u32, u32), DirectLink>,
    endpoint: Endpoint<'a, HardwareData>,
    target: Option<Weak<Node>>,
    direction: Direction,
    sink_monitor: bool,
    capture_ports: usize,
    waiting: Option<Instant>,
    retry_after: Option<Instant>,
}

impl<'a> Hardware<'a> {
    fn open(session: &'a Session, direction: Direction, name: Option<&str>) -> Result<Self> {
        Self::connect(session, direction, name, false)
    }

    fn open_monitor(session: &'a Session, sink: Option<&str>) -> Result<Self> {
        Self::connect(session, Direction::Input, sink, true)
    }

    fn connect(
        session: &'a Session,
        direction: Direction,
        name: Option<&str>,
        sink_monitor: bool,
    ) -> Result<Self> {
        let input = direction == Direction::Input;
        let mut props = properties! {
            "media.type"=>"Audio",
            "media.category"=>if input {"Capture"} else {"Playback"},
            "media.role"=>"Communication",
            "node.latency"=>LIVE_LATENCY
        };
        props.insert(
            "node.link-group",
            if input {
                "denoise-tray-in"
            } else {
                "denoise-tray-out"
            },
        );
        if sink_monitor {
            props.insert("stream.capture.sink", "true");
        }
        let (target, flags) = if let Some(name) = name {
            props.insert("adapter.auto-port-config", PORTS);
            props.insert("node.autoconnect", "false");
            (
                Some(session.target(name, if sink_monitor { false } else { input })?),
                StreamFlags::DONT_RECONNECT,
            )
        } else {
            (None, StreamFlags::AUTOCONNECT)
        };
        let stream = StreamBox::new(
            &session.core,
            if sink_monitor {
                "denoise-tray reference"
            } else if input {
                "denoise-tray capture"
            } else {
                "denoise-tray monitor"
            },
            props,
        )?;
        let data = Rc::new(RefCell::new(HardwareData::default()));
        let listener = stream
            .add_local_listener_with_user_data(data.clone())
            .state_changed(trace_state)
            .param_changed(move |_, data, id, param| {
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let mut state = data.borrow_mut();
                state.configured = false;
                state.invalid = false;
                if let Some(param) = param {
                    let mut info = spa::param::audio::AudioInfoRaw::new();
                    if info.parse(param).is_err()
                        || state.audio.configure(&info, direction).is_err()
                    {
                        state.invalid = true;
                    } else {
                        state.configured = true;
                    }
                }
            })
            .process(move |s, data| {
                let mut state = data.borrow_mut();
                if !state.configured {
                    return;
                }
                if input {
                    read_audio(s, |bytes| {
                        let HardwareData { decoded, audio, .. } = &mut *state;
                        decoded.clear();
                        decode(decoded, bytes);
                        audio.send(decoded);
                    });
                } else {
                    write_audio(s, |bytes| state.audio.render(bytes));
                }
            })
            .register()?;
        connect(&stream, direction, flags)?;
        Ok(Self {
            endpoint: Endpoint {
                _listener: listener,
                stream,
                data,
            },
            target,
            direction,
            sink_monitor,
            capture_ports: 0,
            links: BTreeMap::new(),
            waiting: None,
            retry_after: None,
        })
    }

    fn ready(&self) -> bool {
        self.endpoint.stream.state() == StreamState::Streaming
            && self.endpoint.data.borrow().configured
    }

    fn check(&mut self, session: &Session) -> Result<()> {
        check(&self.endpoint.stream)?;
        let stream = &self.endpoint.stream;
        let ports = session.check_route(stream.node_id(), self.direction)?;
        if self.direction == Direction::Input && self.target.is_some() {
            self.capture_ports = ports;
        }
        if let Some(target) = &self.target {
            ensure!(target.upgrade().is_some(), "{}", tr("disconnect"));
            for link in self.links.values() {
                if let Some(message) = link.error.borrow_mut().take() {
                    bail!("{}: {message}", tr("stream"));
                }
            }
            // A rejected link may be removed before the registry announces it.
            // Bound retries while the normal route timeout is running.
            let count = self.links.len();
            self.links.retain(|_, link| !link.removed.get());
            if count != self.links.len() {
                self.retry_after = Some(Instant::now() + Duration::from_millis(250));
            }
            if self.retry_after.is_none_or(|t| Instant::now() >= t) {
                let pairs = if self.sink_monitor {
                    session.monitor_ports(stream.node_id(), target)
                } else {
                    session.direct_ports(stream.node_id(), target)
                };
                for pair @ (from, to) in pairs {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        self.links.entry(pair)
                    {
                        entry.insert(DirectLink::new(&session.core, from, to)?);
                    }
                }
            }
        }
        let state = self.endpoint.data.borrow();
        ensure!(!state.invalid, "{}", tr("format"));
        // A session manager can leave a stream paused without a link or error.
        if stream.state() == StreamState::Streaming && state.configured {
            self.waiting = None;
        } else {
            let elapsed = self.waiting.get_or_insert_with(Instant::now).elapsed();
            ensure!(
                elapsed < Duration::from_secs(5),
                "{}: {} node={} {:?} configured={}",
                tr("route_timeout"),
                stream.name(),
                stream.node_id(),
                stream.state(),
                state.configured
            );
        }
        Ok(())
    }
}

// Observe the callback on the same PipeWire loop. Keep logging and UI
// updates outside process(), and never count padding as playback.
struct Monitor<'a> {
    output: Hardware<'a>,
    previous: QueueStats,
    trace: Option<Instant>,
}

impl<'a> Monitor<'a> {
    fn new(output: Hardware<'a>) -> Self {
        Self {
            output,
            previous: QueueStats::default(),
            trace: trace_enabled().then(Instant::now),
        }
    }

    fn check(&mut self, session: &Session, feedback: &Feedback, index: usize) -> Result<()> {
        self.output.check(session)?;
        let stats = self.output.endpoint.data.borrow().audio.stats;
        if stats.rendered > self.previous.rendered {
            feedback.mark_active(index);
        }
        if let Some(last) = &mut self.trace {
            if last.elapsed() >= Duration::from_secs(1)
                || stats.transitions != self.previous.transitions
            {
                eprintln!(
                    "PipeWire monitor slot={} sent={} rendered={} drops={} dropped_frames={} primed={} transitions={}",
                    index + 1, stats.sent, stats.rendered, stats.drops, stats.dropped, stats.primed, stats.transitions
                );
                *last = Instant::now();
            }
        }
        self.previous = stats;
        Ok(())
    }
}

pub enum MonitorTarget {
    Off,
    SystemDefault,
    Device(String),
}

pub enum Kind {
    Mic,
    Sink(MonitorTarget),
}

pub struct VirtualDevice {
    pub slot: usize,
    pub name: String,
    pub kind: Kind,
}

fn normalize_capture(samples: &mut [f32], ports: usize) {
    // Direct links sum all source channels into our single DSP port. The
    // system-default route already uses PipeWire's own channel mixer.
    if ports > 1 {
        let scale = 1. / ports as f32;
        for x in samples {
            *x *= scale;
        }
    }
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0f32, |p, x| p.max(x.abs()))
}

fn check_registration(stream: &Stream, start: Instant) -> Result<()> {
    check(stream)?;
    ensure!(
        stream.state() != StreamState::Connecting || start.elapsed() < Duration::from_secs(5),
        "{}: {}",
        tr("registration_timeout"),
        stream.name()
    );
    Ok(())
}

pub struct EchoSettings {
    pub enabled: bool,
    pub sink: Option<String>,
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
    let session = Session::new()?;
    let core = &session.core;
    let mut capture: Option<(Hardware<'_>, Processor)> = None;
    let mut reference: Option<(Hardware<'_>, EchoCanceller)> = None;
    let mut sources = Vec::new();
    let mut sinks = Vec::new();
    for VirtualDevice { slot, name, kind } in devices {
        match kind {
            Kind::Mic => {
                let id = format!("denoise-tray.mic{slot}");
                sources.push((slot - 1, named_microphone(core, LIVE_LATENCY, &id, &name)?));
            }
            Kind::Sink(target) => {
                let id = format!("denoise-tray.sink{slot}");
                let sink = named_sink(core, LIVE_LATENCY, &id, &name)?;
                let monitor = match target {
                    MonitorTarget::Off => Ok(None),
                    MonitorTarget::SystemDefault => {
                        Hardware::open(&session, Direction::Output, None).map(Some)
                    }
                    MonitorTarget::Device(name) => {
                        Hardware::open(&session, Direction::Output, Some(&name)).map(Some)
                    }
                }
                .unwrap_or_else(|e| {
                    feedback.report_error(format!("{} {slot}: {e:#}", tr("monitor")));
                    None
                });
                sinks.push((
                    slot - 1,
                    sink,
                    Processor::live(model, &feedback)?,
                    monitor.map(Monitor::new),
                ));
            }
        }
    }
    let mut block = Vec::new();
    let mut far = Vec::new();
    let mut cancelled = Vec::new();
    let mut clean = Vec::new();
    let registration = Instant::now();
    if trace_enabled() {
        eprintln!(
            "PipeWire live loop starting, {} sources, {} sinks",
            sources.len(),
            sinks.len()
        );
    }
    while !stop.load(Ordering::Acquire) {
        session.iterate(PERIOD)?;
        let mut demand = false;
        for (index, source) in &sources {
            check_registration(&source.stream, registration)?;
            if source.stream.state() == StreamState::Streaming {
                demand = true;
            } else {
                feedback.clear_activity(*index);
            }
        }

        // Publishing a virtual source must not keep the physical mic open.
        // Drop the worker too, so a new call starts without buffered speech.
        if !demand {
            reference = None;
            capture = None;
        } else {
            let status = match &mut capture {
                Some((stream, _)) => stream.check(&session),
                None => Hardware::open(&session, Direction::Input, input.as_deref())
                    .and_then(|stream| Ok((stream, Processor::live(model, &feedback)?)))
                    .map(|pair| {
                        capture = Some(pair);
                        if echo.enabled {
                            reference = Hardware::open_monitor(&session, echo.sink.as_deref())
                                .and_then(|stream| Ok((stream, EchoCanceller::new()?)))
                                .map_err(|e| {
                                    feedback.report_error(format!("{}: {e:#}", tr("aec_error")));
                                })
                                .ok();
                        }
                    }),
            };
            if let Err(e) = status {
                if sinks.is_empty() {
                    return Err(e.context(tr("mic")));
                }
                feedback.report_error(format!("{}\n{e:#}", tr("mic_fallback")));
                capture = None;
                reference = None;
                for (index, _) in sources.drain(..) {
                    feedback.clear_activity(index);
                }
            }
        }
        let mut level = 0f32;
        // The sink runs even when no microphone samples are available.
        for (index, sink, pipeline, monitor) in &mut sinks {
            check_registration(&sink.stream, registration)?;
            if let Some(output) = monitor {
                if let Err(e) = output.check(&session, &feedback, *index) {
                    feedback.clear_activity(*index);
                    feedback.report_error(format!("{} {}: {e:#}", tr("monitor"), *index + 1));
                    *monitor = None;
                }
            }
            let mut samples = sink.data.borrow_mut();
            pipeline.update(&samples, &mut clean)?;
            if pipeline.take_dropped() {
                feedback.overloaded.store(true, Ordering::Relaxed);
            }
            samples.clear();
            if !clean.is_empty() {
                if capture.is_none() {
                    level = level.max(peak(&clean));
                }
                if let Some(monitor) = monitor {
                    let mut state = monitor.output.endpoint.data.borrow_mut();
                    if state.configured {
                        state.audio.send(&clean);
                    }
                }
            }
        }
        if let Some((stream, pipeline)) = &mut capture {
            stream.endpoint.data.borrow_mut().audio.drain(&mut block);
            normalize_capture(&mut block, stream.capture_ports);
            let mut reference_failed = false;
            let input = if let Some((monitor, aec)) = reference.as_mut() {
                match monitor.check(&session) {
                    Ok(()) if monitor.ready() => {
                        monitor.endpoint.data.borrow_mut().audio.drain(&mut far);
                        normalize_capture(&mut far, monitor.capture_ports);
                        aec.process(&block, Some(&far), &mut cancelled);
                    }
                    Ok(()) => {
                        // Until format negotiation and linking finish, forward
                        // the mic without teaching AEC against absent playback.
                        monitor.endpoint.data.borrow_mut().audio.drain(&mut far);
                        aec.process(&block, None, &mut cancelled);
                    }
                    Err(e) => {
                        feedback.report_error(format!("{}: {e:#}", tr("aec_error")));
                        aec.process(&block, None, &mut cancelled);
                        reference_failed = true;
                    }
                }
                &cancelled
            } else {
                &block
            };
            if reference_failed {
                reference = None;
            }
            // Each virtual mic may connect at a different time. Skip older
            // audio without resetting the model shared by existing clients.
            let backlog = pipeline.backlog();
            pipeline.update(input, &mut clean)?;
            if pipeline.take_dropped() {
                feedback.overloaded.store(true, Ordering::Relaxed);
            }
            level = peak(&clean);
            for (index, source) in &sources {
                if source.stream.state() == StreamState::Streaming {
                    let mut player = source.data.borrow_mut();
                    player.connect_live(backlog);
                    player.push_live(&clean);
                    if !clean.is_empty() {
                        feedback.mark_active(*index);
                    }
                }
            }
        }
        if level > 0. {
            feedback.record_level(level);
        }
    }
    if trace_enabled() {
        eprintln!(
            "PipeWire live loop stopped by UI after {:?}",
            registration.elapsed()
        );
    }
    Ok(())
}

// The caller owns the link proxy for as long as audio should flow.
fn link(core: &pw::core::Core, from: u32, to: u32) -> Result<pw::link::Link> {
    Ok(core.create_object(
        "link-factory",
        &properties! {
            "link.output.port"=>from.to_string(),
            "link.input.port"=>to.to_string()
        },
    )?)
}

// Streaming can precede delivery of the first usable buffer. Repeat a
// positive sample (which cannot match SYNC) until it crosses each link.
const PILOT: f32 = 1. / 64.;

fn prime(player: &mut Playback) {
    player.drained = true;
    player.queue.resize(player.quantum.max(1), PILOT);
}

struct Probe {
    audio: Vec<f32>,
    recording: Recording,
    output: Processor,
    monitor: AudioQueue,
    clean: Vec<f32>,
    processed: usize,
}
impl Probe {
    fn new(input: &Audio, model: &str) -> Result<Self> {
        let mut audio = Vec::with_capacity(input.length());
        if input.rate == 48000 {
            audio.extend_from_slice(&input.samples);
        } else {
            let mut converter = nnnoiseless::Resampler::new(input.rate as f64, 48000., 1);
            converter.process(&input.samples, &mut audio);
            converter.flush(&mut audio);
        }
        audio.resize(input.length(), 0.);
        // Distinguish the call from the simultaneous microphone signal.
        audio.reverse();
        Ok(Self {
            output: Processor::verification(Pipeline::new(model, 48000)?, usize::MAX)?,
            monitor: AudioQueue::verification(audio.len() + 1),
            clean: Vec::new(),
            audio,
            recording: Recording::default(),
            processed: 0,
        })
    }
    fn start(&self, player: &mut Playback) {
        player.queue.extend(SYNC);
        player.queue.extend(&self.audio);
        player.drained = true;
    }
    fn receive(&mut self, samples: &[f32]) -> Result<()> {
        if self.processed == self.audio.len() {
            return Ok(());
        }
        self.recording.append_samples(samples.iter().copied());
        let Some(offset) = self.recording.offset else {
            return Ok(());
        };
        let end = (self.recording.data.len() - offset).min(self.audio.len());
        let payload = &self.recording.data[offset + self.processed..offset + end];
        ensure!(
            payload == &self.audio[self.processed..end],
            "virtual sink playback mismatch at block starting {}",
            self.processed
        );
        if !payload.is_empty() {
            self.clean.clear();
            self.output.poll(&mut self.clean)?;
            self.monitor.send(&self.clean);
            self.output.submit(payload, end == self.audio.len())?;
        }
        self.processed = end;
        Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        self.clean.clear();
        self.output.drain(&mut self.clean)?;
        self.monitor.send(&self.clean);
        Ok(())
    }
    fn verify(mut self, model: &str) -> Result<()> {
        self.drain()?;
        let actual = self.monitor.recorded();
        let mut expected = Vec::new();
        Pipeline::new(model, 48000)?.push(&self.audio, true, &mut expected)?;
        ensure!(
            actual == expected,
            "denoised monitor mismatch ({} of {} samples received)",
            actual.len(),
            expected.len()
        );
        eprintln!(
            "virtual sink to monitor: {} frames match offline denoising",
            actual.len()
        );
        Ok(())
    }
}

pub fn test(input: Audio, pipeline: Pipeline, model: &str) -> Result<Vec<f32>> {
    let block = (input.rate / 100).max(1) as usize;
    let mut pipeline = Processor::verification(pipeline, block)?;
    let mut probe = Probe::new(&input, model)?;
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None).context("connect to PipeWire")?;
    let source = microphone(&core, TEST_LATENCY)?;
    let sink = sink(&core, TEST_LATENCY)?;
    // A second native client plays the call and records the microphone.
    let client = context.connect_rc(None)?;
    let recorder = capture(
        StreamBox::new(
            &client,
            "denoise-tray recorder",
            properties! {
                "media.type"=>"Audio","media.category"=>"Capture","target.object"=>NAME,
                "node.autoconnect"=>"false","node.dont-fallback"=>"true","node.latency"=>TEST_LATENCY,
                "adapter.auto-port-config"=>PORTS
            },
        )?,
        Recording::append,
    )?;
    let player = playback(StreamBox::new(
        &client,
        "denoise-tray caller",
        properties! {
            "media.type"=>"Audio","media.category"=>"Playback","target.object"=>SINK,
            "node.autoconnect"=>"false","node.dont-fallback"=>"true","node.latency"=>TEST_LATENCY,
            "adapter.auto-port-config"=>PORTS
        },
    )?)?;
    let streams = [
        &source.stream,
        &sink.stream,
        &recorder.stream,
        &player.stream,
    ];
    let begin = Instant::now();
    let wait = || -> Result<()> {
        main.loop_().iterate(pw::loop_::Timeout::Finite(PERIOD));
        for s in streams {
            check(s)?;
        }
        Ok(())
    };
    while streams.iter().any(|s| s.state() == StreamState::Connecting) {
        wait()?;
        ensure!(
            begin.elapsed() < Duration::from_secs(5),
            "PipeWire registration timed out"
        );
    }
    eprintln!(
        "Denoised Microphone node={} Denoised Output node={}",
        source.stream.node_id(),
        sink.stream.node_id()
    );
    // A stream can be Paused before the daemon publishes its DSP port.
    // Watch on the same connection that will request both links.
    let nodes = streams.map(|s| s.node_id());
    let ports = Rc::new(RefCell::new([None; 4]));
    let found = ports.clone();
    let registry = core.get_registry()?;
    let _listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != pw::types::ObjectType::Port {
                return;
            }
            let Some(node) = global
                .props
                .and_then(|p| p.get("node.id")?.parse::<u32>().ok())
            else {
                return;
            };
            if let Some(i) = nodes.iter().position(|&id| id == node) {
                // DSP-mode nodes expose both directions: the mic/caller send
                // from their output port, the sink/recorder read on input.
                let want = ["out", "in", "in", "out"][i];
                let direction = global
                    .props
                    .and_then(|p| p.get("port.direction"))
                    .unwrap_or(want);
                if direction == want {
                    found.borrow_mut()[i] = Some(global.id);
                }
            }
        })
        .register();
    while ports.borrow().contains(&None) {
        wait()?;
        ensure!(
            begin.elapsed() < Duration::from_secs(5),
            "PipeWire port registration timed out: {:?}",
            ports.borrow()
        );
    }
    let [mic, sink_port, record, call] = ports.borrow().map(Option::unwrap);
    let _mic_link = link(&core, mic, record)?;
    let _call_link = link(&core, call, sink_port)?;
    while streams.iter().any(|s| s.state() != StreamState::Streaming) {
        wait()?;
        ensure!(
            begin.elapsed() < Duration::from_secs(10),
            "PipeWire duplex links did not start"
        );
    }
    // Keep the one-shot markers and payloads out of startup buffers.
    let mut mic_ready = false;
    let mut call_ready = false;
    while !mic_ready || !call_ready {
        prime(&mut source.data.borrow_mut());
        prime(&mut player.data.borrow_mut());
        wait()?;
        let mut mic = recorder.data.borrow_mut();
        let mut call = sink.data.borrow_mut();
        mic_ready |= mic.data.contains(&PILOT);
        call_ready |= call.contains(&PILOT);
        mic.data.clear();
        call.clear();
        ensure!(
            begin.elapsed() < Duration::from_secs(12),
            "duplex warmup timed out (mic={mic_ready}, call={call_ready}, rendered mic={} call={} frames)",
            source.data.borrow().clock,
            player.data.borrow().clock,
        );
    }
    *recorder.data.borrow_mut() = Recording::default();
    *source.data.borrow_mut() = Playback::default();
    *player.data.borrow_mut() = Playback::default();
    source.data.borrow_mut().queue.extend(SYNC);
    probe.start(&mut player.data.borrow_mut());
    let length = input.length();
    let mut cursor = 0;
    let mut output = Vec::new();
    let mut first = None;
    loop {
        wait()?;
        ensure!(
            begin.elapsed().as_secs_f64() < length as f64 / 48000. + 15.,
            "duplex test timed out (monitor received {} frames, sink captured {}, call sync={:?}, mic sync={:?}, streams={:?})",
            probe.processed,
            probe.recording.data.len(),
            probe.recording.offset,
            recorder.data.borrow().offset,
            streams.map(|s| s.state())
        );
        let mut call = sink.data.borrow_mut();
        if !call.is_empty() {
            probe.receive(&call)?;
            call.clear();
        }
        let mut p = source.data.borrow_mut();
        ensure!(
            p.gaps == 0,
            "source underrun at graph frame {}, {} queued, {} input frames submitted",
            p.clock,
            p.queue.len(),
            cursor
        );
        let mut r = recorder.data.borrow_mut();
        if let Some(offset) = r.offset {
            if r.data.len() >= offset + length && probe.processed == length {
                let latency = r
                    .received
                    .unwrap()
                    .duration_since(first.context("unexpected microphone prefix")?);
                eprintln!(
                    "input to recorded prefix={latency:?} quantum={} frames underruns={}",
                    p.quantum, p.gaps
                );
                probe.verify(model)?;
                return Ok(r.data.drain(offset..offset + length).collect());
            }
        }
        let available = (p.clock * input.rate as usize / 48000).min(input.samples.len());
        output.clear();
        p.drained |= pipeline.poll(&mut output)?;
        p.queue.extend(&output);
        let end = if available == input.samples.len() {
            available
        } else {
            available / block * block
        };
        if cursor < end {
            first.get_or_insert_with(Instant::now);
            pipeline.submit(&input.samples[cursor..end], end == input.samples.len())?;
            cursor = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_handles_wrapped_samples_and_damaged_buffers() {
        let data = [0.125f32, -0.25, 0.5, -1.];
        let bytes: Vec<_> = data.into_iter().flat_map(f32::to_le_bytes).collect();
        for offset in 0..bytes.len() {
            let mut ring = bytes.clone();
            ring.rotate_right(offset);
            let mut samples = Vec::new();
            read_chunk(&ring, offset + ring.len(), usize::MAX, 0, |b| {
                decode(&mut samples, b)
            });
            assert_eq!(samples, data);
        }
        for flag in [
            spa::sys::SPA_CHUNK_FLAG_CORRUPTED,
            spa::sys::SPA_CHUNK_FLAG_EMPTY,
        ] {
            let mut samples = Vec::new();
            read_chunk(&[0xff; 8192], 17, 5105, flag, |b| decode(&mut samples, b));
            assert_eq!(samples, vec![0.; 5105 / 4]);
        }
        read_chunk(&[], 42, 100, 0, |_| panic!("no frames"));
    }

    #[test]
    fn direct_mono_mix_preserves_dual_mono_level_and_negative_peaks() {
        let mut data = [0.25, -1.5, 0.];
        normalize_capture(&mut data, 2);
        assert_eq!(data, [0.125, -0.75, 0.]);
        normalize_capture(&mut data, 1);
        assert_eq!(peak(&data), 0.75);
        assert_eq!(peak(&[]), 0.);
    }

    #[test]
    fn gain_changes_reach_the_running_microphone() -> Result<()> {
        let run = |settings: [f32; 2]| -> Result<[f32; 2]> {
            let feedback = Arc::new(Feedback::default());
            let mut pipeline = Processor::live("rnnoise", &feedback)?;
            let mut p = Playback::default();
            let mut clean = Vec::new();
            let mut buf = [0; 480 * 4];
            let mut peaks = [0.; 2];
            let tone: Vec<_> = (0..480)
                .map(|i| 0.05 * (i as f32 * std::f32::consts::TAU / 240.).sin())
                .collect();
            for (db, value) in settings.into_iter().zip(&mut peaks) {
                feedback.set_gain(db);
                let mut heard = Vec::new();
                for tick in 0..16 {
                    pipeline.update(&tone, &mut clean)?;
                    pipeline.drain(&mut clean)?;
                    p.push_live(&clean);
                    p.render(&mut buf);
                    // Let the previous setting clear the queue and gain ramp.
                    if tick >= 12 {
                        decode(&mut heard, &buf);
                    }
                }
                *value = peak(&heard);
                assert!(*value > 0. && !feedback.take_limited());
            }
            Ok(peaks)
        };
        let reference = run([0., 0.])?;
        let live = run([6., -6.])?;
        assert!((live[0] / reference[0] - 1.9952623).abs() < 1e-5);
        assert!((live[1] / reference[1] - 0.5011872).abs() < 1e-5);
        Ok(())
    }

    #[test]
    fn late_microphone_skips_in_flight_audio_without_cutting_other_clients() -> Result<()> {
        let mut processor = Processor::live("rnnoise", &Arc::new(Feedback::default()))?;
        processor.submit(&[0.25; 960], false)?;
        let mut existing = Playback::default();
        existing.connect_live(0);
        let mut late = Playback::default();
        late.connect_live(processor.backlog());
        for p in [&mut existing, &mut late] {
            p.push_live(&[0.25; 960]);
            p.connect_live(0);
            p.push_live(&[0.25; 48]);
            p.push_live(&[0.5; 480]);
        }
        assert_eq!(existing.queue.len(), 1488);
        assert_eq!(late.queue, [0.5; 480]);
        Ok(())
    }

    #[test]
    fn large_first_quantum_survives_before_first_render() {
        let mut p = Playback::default();
        p.push_live(&[0.125; 4096]);
        p.render(&mut [0; 4096 * 4]);
        assert_eq!(p.queue.len(), 4096);
    }

    #[test]
    fn live_audio_survives_misaligned_hops_and_batched_callbacks() {
        for quantum in [128, 256, 480, 1024] {
            for hop in [320, 480, 512] {
                let mut p = Playback::default();
                let mut buf = vec![0; quantum * 4];
                p.render(&mut buf);
                let signal: Vec<_> = (0..100 * quantum).map(|i| i as f32 / 131072.).collect();
                let mut sent = 0;
                let mut heard = Vec::new();
                for tick in 1..=100 {
                    // The main loop sometimes delivers two callbacks together.
                    if tick % 9 != 0 {
                        let end = tick * quantum / hop * hop;
                        p.push_live(&signal[sent..end]);
                        sent = end;
                    }
                    p.render(&mut buf);
                    if p.started {
                        decode(&mut heard, &buf);
                    }
                }
                assert_eq!(p.gaps, 0, "quantum={quantum} hop={hop}");
                assert!(!heard.is_empty());
                assert_eq!(heard.len() + p.queue.len(), sent);
                assert_eq!(heard, signal[..heard.len()]);
            }
        }
    }

    #[test]
    fn live_gaps_and_backlog_cuts_use_short_ramps() {
        let mut p = Playback::default();
        let mut buf = [0; 128 * 4];
        p.render(&mut buf);
        p.push_live(&[0.5; 768]);
        for _ in 0..6 {
            p.render(&mut buf);
        }
        let mut render = |p: &mut Playback| {
            p.render(&mut buf);
            let mut samples = Vec::new();
            decode(&mut samples, &buf);
            assert!(samples
                .windows(2)
                .all(|pair| (pair[1] - pair[0]).abs() < 0.025));
            samples
        };
        let down = render(&mut p);
        assert_eq!(p.gaps, 1);
        assert!(down[0] > 0.47 && down[48] == 0.);
        p.push_live(&[-0.5; 768]);
        let up = render(&mut p);
        assert!(up[0].abs() < 0.025 && up[48] == -0.5);
        p.push_live(&[0.5; 4096]);
        assert!(p.queue.len() <= 2048);
        let recovered = render(&mut p);
        assert!(recovered[0] < -0.47 && recovered[48] == 0.5);
    }

    #[test]
    fn discarded_startup_buffers_do_not_consume_the_call() -> Result<()> {
        let input = Audio {
            rate: 48000,
            samples: vec![0.125; 24],
        };
        let mut probe = Probe::new(&input, "i10")?;
        let mut player = Playback::default();
        let mut buf = [0; 64];
        for _ in 0..3 {
            prime(&mut player);
            player.render(&mut buf);
        }
        let mut received = Vec::new();
        decode(&mut received, &buf);
        assert!(received.contains(&PILOT));
        // A final pilot buffer can still be in flight when both legs are ready.
        probe.receive(&received)?;
        player = Playback::default();
        probe.start(&mut player);
        while !player.queue.is_empty() {
            player.render(&mut buf);
            received.clear();
            decode(&mut received, &buf);
            probe.receive(&received)?;
        }
        assert_eq!(probe.processed, input.length());
        probe.verify("i10")
    }

    #[test]
    fn framing_survives_negotiation_silence_and_split_marker() {
        let mut p = Playback::default();
        let mut r = Recording::default();
        let mut buf = [0u8; 32];
        p.render(&mut buf);
        r.append(&buf);
        p.queue.extend(SYNC);
        p.queue.extend([0.125, -0.25]);
        p.drained = true;
        for _ in 0..2 {
            p.render(&mut buf);
            r.append(&buf);
        }
        let offset = r.offset.unwrap();
        assert_eq!(&r.data[offset..offset + 2], &[0.125, -0.25]);
        assert_eq!(p.gaps, 0);
    }

    #[test]
    fn caller_reaches_monitor_for_every_model() -> Result<()> {
        let input = Audio {
            rate: 22050,
            samples: (0..2531)
                .map(|i| ((i * 31 % 101) as f32 - 50.) / 256.)
                .collect(),
        };
        for model in crate::dsp::MODELS {
            let mut probe = Probe::new(&input, model)?;
            let mut caller = Playback::default();
            probe.start(&mut caller);
            probe.receive(&[0.; 67])?;
            // Split the marker and straddle both model and graph boundaries.
            for quantum in [7, 256, 480, 1024, 128].into_iter().cycle().take(25) {
                let mut buf = vec![0; 4 * quantum];
                caller.render(&mut buf);
                let mut samples = Vec::new();
                decode(&mut samples, &buf);
                probe.receive(&samples)?;
                // There is no graph clock pacing this in-memory fixture.
                probe.drain()?;
                if caller.queue.is_empty() {
                    break;
                }
            }
            assert_eq!(probe.processed, input.length());
            probe.verify(model)?;
        }
        Ok(())
    }

    #[test]
    fn damaged_call_fails_verification() -> Result<()> {
        let input = Audio {
            rate: 48000,
            samples: vec![0.1; 480],
        };
        let mut probe = Probe::new(&input, "rnnoise")?;
        probe.receive(&SYNC)?;
        assert!(probe.receive(&[0.; 480]).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod demand_test {
    use super::*;

    /// Run against a private daemon without a session manager. Both ends are synthetic.
    #[test]
    #[ignore = "requires isolated PipeWire daemon and pw-link"]
    fn last_listener_releases_capture_and_can_reconnect() -> Result<()> {
        ensure!(
            std::env::var("PIPEWIRE_REMOTE").as_deref() == Ok("denoise-test"),
            "use an isolated daemon"
        );
        let session = Session::new()?;
        let input = named_microphone(&session.core, LIVE_LATENCY, "test.input", "Test Input")?;
        let output = named_sink(
            &session.core,
            LIVE_LATENCY,
            "test.listener",
            "Test Listener",
        )?;
        let wait = |condition: &dyn Fn() -> bool| -> Result<()> {
            let start = Instant::now();
            while !condition() {
                ensure!(
                    start.elapsed() < Duration::from_secs(5),
                    "state change timed out"
                );
                session.iterate(PERIOD)?;
            }
            Ok(())
        };
        wait(&|| {
            input.stream.state() == StreamState::Paused
                && output.stream.state() == StreamState::Paused
        })?;
        let stop = Stop::default();
        let flag = stop.clone();
        let worker = std::thread::spawn(move || {
            live(
                Some("test.input".into()),
                vec![VirtualDevice {
                    slot: 1,
                    name: "Test Microphone".into(),
                    kind: Kind::Mic,
                }],
                "rnnoise",
                EchoSettings {
                    enabled: false,
                    sink: None,
                },
                flag,
                Arc::new(Feedback::default()),
            )
        });
        let ports = |direction: &str, prefix: &str| -> Option<String> {
            let result = std::process::Command::new("pw-link")
                .arg(direction)
                .output()
                .ok()?;
            String::from_utf8(result.stdout)
                .ok()?
                .lines()
                .find(|s| s.starts_with(prefix))
                .map(str::to_owned)
        };
        let check = || -> Result<()> {
            wait(&|| ports("-o", "denoise-tray.mic1:").is_some())?;
            let source = ports("-o", "denoise-tray.mic1:").context("missing source")?;
            let listener = ports("-i", "test.listener:").context("missing listener")?;
            assert_eq!(input.stream.state(), StreamState::Paused);
            for _ in 0..2 {
                for (disconnect, state) in
                    [(false, StreamState::Streaming), (true, StreamState::Paused)]
                {
                    let mut command = std::process::Command::new("pw-link");
                    if disconnect {
                        command.arg("-d");
                    }
                    ensure!(
                        command.args([&source, &listener]).status()?.success(),
                        "pw-link failed"
                    );
                    wait(&|| input.stream.state() == state)?;
                }
            }
            Ok(())
        };
        let result = check();
        stop.store(true, Ordering::Release);
        worker.join().unwrap()?;
        result
    }
}
