use crate::lang::tr;
use anyhow::{ensure, Context, Result};
use nnnoiseless::Resampler;
use pipewire as pw;
use pw::spa::{
    param::audio::{AudioFormat, AudioInfoRaw},
    utils::Direction,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub fn trace_enabled() -> bool {
    std::env::var_os("DENOISE_TRAY_TRACE").is_some()
}

pub type Stop = Arc<AtomicBool>;
pub const MAX_GAIN_DB: f32 = 6.;
const VIRTUAL_PREFIX: &str = "denoise-tray.";

pub struct Feedback {
    level: AtomicU32,
    limited: AtomicBool,
    pub overloaded: AtomicBool,
    gain: AtomicU32,
    epoch: Instant,
    activity: [AtomicU64; 6],
    error: Mutex<Option<String>>,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            level: AtomicU32::new(0),
            limited: AtomicBool::new(false),
            overloaded: AtomicBool::new(false),
            gain: AtomicU32::new(1f32.to_bits()),
            epoch: Instant::now(),
            activity: Default::default(),
            error: Mutex::default(),
        }
    }
}

impl Feedback {
    pub fn set_gain(&self, db: f32) {
        let linear = if db.is_finite() {
            10f32.powf(db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB) / 20.)
        } else {
            1.
        };
        self.gain.store(linear.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    pub fn mark_limited(&self) {
        self.limited.store(true, Ordering::Relaxed);
    }

    pub fn take_limited(&self) -> bool {
        self.limited.swap(false, Ordering::Relaxed)
    }

    pub fn record_level(&self, peak: f32) {
        // Positive finite floats have the same order as their bit patterns.
        // Keep the loudest block from any output until the next UI poll.
        if peak.is_finite() && peak > 0. {
            self.level
                .fetch_max(peak.min(1.).to_bits(), Ordering::Relaxed);
        }
    }

    // Store an expiry time so a delayed UI poll cannot revive stale activity.
    pub fn mark_active(&self, index: usize) {
        self.activity[index].store(
            self.epoch.elapsed().as_millis() as u64 + 250,
            Ordering::Relaxed,
        );
    }

    pub fn clear_activity(&self, index: usize) {
        self.activity[index].store(0, Ordering::Relaxed);
    }

    pub fn active(&self, index: usize) -> bool {
        let until = self.activity[index].load(Ordering::Relaxed);
        (self.epoch.elapsed().as_millis() as u64) < until
    }

    pub fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }
    pub fn report_error(&self, message: String) {
        if let Ok(mut slot) = self.error.lock() {
            slot.get_or_insert(message);
        }
    }
    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok()?.take()
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub label: String,
    pub input: bool,
    pub virtual_node: bool,
    pub monitor: bool,
}

impl Node {
    fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        let input = match get("media.class")? {
            "Audio/Source" => true,
            "Audio/Sink" => false,
            _ => return None,
        };
        // Registry ids and object serials change when hardware is reconnected.
        let name = get("node.name")?;
        if name.is_empty() || name.starts_with(VIRTUAL_PREFIX) || name.contains(['\n', '\r']) {
            return None;
        }
        let label = ["node.description", "node.nick"]
            .into_iter()
            .filter_map(&get)
            .find(|s| !s.trim().is_empty())
            .unwrap_or(name);
        Some(Self {
            name: name.into(),
            label: label.into(),
            input,
            virtual_node: matches!(get("node.virtual"), Some("true" | "1")),
            monitor: name.ends_with(".monitor") || matches!(get("device.class"), Some("monitor")),
        })
    }
}

type Nodes = BTreeMap<u32, Rc<Node>>;

// A weak reference expires on global_remove even if the server immediately
// recycles the numeric id or publishes another node with the same name.
fn find_target(nodes: &Nodes, name: &str, input: bool) -> Option<Weak<Node>> {
    nodes
        .values()
        .find(|n| n.name == name && n.input == input)
        .map(Rc::downgrade)
}

#[derive(Default)]
struct Routes {
    // Our virtual devices are hidden from the selector, but a session manager
    // or external patchbay can still connect a stream back to one of them.
    virtual_devices: BTreeSet<u32>,
    // Global port ID -> (node ID, input port)
    ports: BTreeMap<u32, (u32, bool)>,
    // Global link ID -> (output port ID, input port ID)
    links: BTreeMap<u32, (u32, u32)>,
}

impl Routes {
    fn remove(&mut self, id: u32) {
        self.virtual_devices.remove(&id);
        self.links.remove(&id);
        if self.ports.remove(&id).is_some() {
            // A port ID can be recycled before a link removal is observed.
            self.links.retain(|_, (from, to)| *from != id && *to != id);
        }
    }

    fn check_route(&self, stream: u32, direction: Direction) -> Result<usize> {
        let capture = direction == Direction::Input;
        let mut count = 0;
        for &(from, to) in self.links.values() {
            let (local, remote) = if capture { (to, from) } else { (from, to) };
            if self.ports.get(&local) != Some(&(stream, capture)) {
                continue;
            }
            if let Some(&(node, _)) = self.ports.get(&remote) {
                ensure!(
                    !self.virtual_devices.contains(&node),
                    "{}",
                    tr("feedback_loop")
                );
                count += 1;
            }
        }
        Ok(count)
    }

    fn ports_for(&self, stream: u32, target: u32, capture: bool) -> Vec<(u32, u32)> {
        let Some((&local, _)) = self.ports.iter().find(|&(_, &p)| p == (stream, capture)) else {
            return Vec::new();
        };
        self.ports
            .iter()
            .filter(|&(_, &p)| p == (target, !capture))
            .map(|(&remote, _)| {
                if capture {
                    (remote, local)
                } else {
                    (local, remote)
                }
            })
            .filter(|pair| !self.links.values().any(|linked| linked == pair))
            .collect()
    }

    // Sink monitor ports are outputs on an Audio/Sink node.
    fn monitor_ports(&self, stream: u32, sink: u32) -> Vec<(u32, u32)> {
        let Some((&local, _)) = self.ports.iter().find(|&(_, &p)| p == (stream, true)) else {
            return Vec::new();
        };
        self.ports
            .iter()
            .filter(|&(_, &p)| p == (sink, false))
            .map(|(&remote, _)| (remote, local))
            .filter(|pair| !self.links.values().any(|linked| linked == pair))
            .collect()
    }
}

pub struct Session {
    _listener: pw::registry::Listener,
    _core_listener: pw::core::Listener,
    failure: Rc<RefCell<Option<String>>>,
    routes: Rc<RefCell<Routes>>,
    _registry: pw::registry::RegistryRc,
    nodes: Rc<RefCell<Nodes>>,
    pub core: pw::core::CoreRc,
    main: pw::main_loop::MainLoopRc,
}

impl Session {
    pub fn new() -> Result<Self> {
        if trace_enabled() {
            eprintln!("PipeWire connecting on {:?}", std::thread::current().id());
        }
        pw::init();
        let main = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&main, None)?;
        let core = context.connect_rc(None).context(tr("connect"))?;
        let registry = core.get_registry_rc()?;
        let nodes = Rc::new(RefCell::new(BTreeMap::new()));
        let added = nodes.clone();
        let removed = nodes.clone();
        let routes = Rc::new(RefCell::new(Routes::default()));
        let added_routes = routes.clone();
        let removed_routes = routes.clone();
        let listener = registry
            .add_listener_local()
            .global(move |global| {
                use pw::types::ObjectType;
                let Some(props) = global.props else { return };
                let id = |key| props.get(key)?.parse::<u32>().ok();
                match global.type_ {
                    ObjectType::Node => {
                        if props
                            .get("node.name")
                            .is_some_and(|n| n.starts_with(VIRTUAL_PREFIX))
                            && matches!(
                                props.get("media.class"),
                                Some("Audio/Source" | "Audio/Sink")
                            )
                        {
                            added_routes.borrow_mut().virtual_devices.insert(global.id);
                        } else if let Some(node) = Node::parse(|k| props.get(k)) {
                            added.borrow_mut().insert(global.id, Rc::new(node));
                        }
                    }
                    ObjectType::Port => {
                        if matches!(props.get("port.control"), Some("true" | "1"))
                            || props
                                .get("format.dsp")
                                .is_some_and(|f| !f.contains("audio"))
                        {
                            return;
                        }
                        if let (Some(node), Some(dir @ ("in" | "out"))) =
                            (id("node.id"), props.get("port.direction"))
                        {
                            added_routes
                                .borrow_mut()
                                .ports
                                .insert(global.id, (node, dir == "in"));
                        }
                    }
                    ObjectType::Link => {
                        if let (Some(from), Some(to)) =
                            (id("link.output.port"), id("link.input.port"))
                        {
                            added_routes
                                .borrow_mut()
                                .links
                                .insert(global.id, (from, to));
                        }
                    }
                    _ => {}
                }
            })
            .global_remove(move |id| {
                removed.borrow_mut().remove(&id);
                removed_routes.borrow_mut().remove(id);
            })
            .register();
        let done = Rc::new(Cell::new(false));
        let complete = done.clone();
        let pending = core.sync(0)?;
        let failure = Rc::new(RefCell::new(None));
        let failed = failure.clone();
        let core_listener = core
            .add_listener_local()
            .error(move |id, seq, code, message| {
                eprintln!("PipeWire error object={id} seq={seq} code={code}: {message}");
                if id == pw::core::PW_ID_CORE {
                    *failed.borrow_mut() = Some(message.to_owned());
                }
            })
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    complete.set(true);
                }
            })
            .register();
        let session = Self {
            _listener: listener,
            _core_listener: core_listener,
            failure,
            routes,
            _registry: registry,
            nodes,
            core,
            main,
        };
        let start = Instant::now();
        while !done.get() {
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "{}",
                tr("connect")
            );
            session.iterate(Duration::from_millis(20))?;
        }
        if trace_enabled() {
            eprintln!(
                "PipeWire core sync complete, {} devices",
                session.nodes.borrow().len()
            );
        }
        Ok(session)
    }

    pub fn iterate(&self, timeout: Duration) -> Result<()> {
        let result = self
            .main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(timeout));
        if result < 0 {
            let error = std::io::Error::from_raw_os_error(-result);
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error).context(tr("connect"));
            }
        }
        if let Some(message) = self.failure.borrow_mut().take() {
            anyhow::bail!("{}: {message}", tr("connect"));
        }
        Ok(())
    }

    pub fn direct_ports(&self, stream: u32, target: &Weak<Node>) -> Vec<(u32, u32)> {
        let nodes = self.nodes.borrow();
        let Some((&id, node)) = nodes.iter().find(|(_, n)| target.ptr_eq(&Rc::downgrade(n))) else {
            return Vec::new();
        };
        self.routes.borrow().ports_for(stream, id, node.input)
    }

    pub fn monitor_ports(&self, stream: u32, target: &Weak<Node>) -> Vec<(u32, u32)> {
        let nodes = self.nodes.borrow();
        let Some((&id, _)) = nodes.iter().find(|(_, n)| target.ptr_eq(&Rc::downgrade(n))) else {
            return Vec::new();
        };
        self.routes.borrow().monitor_ports(stream, id)
    }

    pub fn check_route(&self, stream: u32, direction: Direction) -> Result<usize> {
        self.routes.borrow().check_route(stream, direction)
    }

    pub fn target(&self, name: &str, input: bool) -> Result<Weak<Node>> {
        find_target(&self.nodes.borrow(), name, input).with_context(|| {
            format!(
                "{}: {name}",
                tr(if input { "no_input" } else { "no_output" })
            )
        })
    }
}

// Bridge hard edits in a live stream without changing steady-state samples
// or adding latency. If the quantum is short, continue across callbacks.
#[derive(Default)]
pub struct Fade {
    last: f32,
    start: f32,
    remaining: usize,
    length: usize,
}

impl Fade {
    pub fn discontinuity(&mut self, frames: usize) {
        self.start = self.last;
        self.length = frames;
        self.remaining = frames;
    }

    pub fn process(&mut self, mut sample: f32) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            let mix = self.remaining as f32 / self.length as f32;
            sample += (self.start - sample) * mix;
        }
        self.last = sample;
        sample
    }
}

// All callbacks run on the worker's PipeWire loop. The queue holds 48 kHz
// samples for capture and device-rate samples for monitor playback.
#[derive(Default)]
pub struct AudioQueue {
    queue: VecDeque<f32>,
    converter: Option<Resampler>,
    scratch: Vec<f32>,
    pub stats: QueueStats,
    limit: usize,
    headroom: usize,
    hop: usize,
    fade: Fade,
}

#[derive(Clone, Copy, Default)]
pub struct QueueStats {
    pub sent: u64,
    pub rendered: u64,
    pub drops: u64,
    pub dropped: u64,
    pub primed: bool,
    pub transitions: u64,
}

impl AudioQueue {
    pub fn verification(frames: usize) -> Self {
        Self {
            limit: frames,
            ..Self::default()
        }
    }
    pub fn recorded(&self) -> Vec<f32> {
        self.queue.iter().copied().collect()
    }

    pub fn configure(&mut self, info: &AudioInfoRaw, direction: Direction) -> Result<()> {
        let rate = info.rate();
        ensure!(
            info.format() == AudioFormat::F32LE && info.channels() == 1 && rate > 0,
            "{}",
            tr("format")
        );
        let (from, to) = if direction == Direction::Input {
            (rate, 48000)
        } else {
            (48000, rate)
        };
        *self = Self {
            converter: (from != to).then(|| Resampler::new(from as f64, to as f64, 1)),
            limit: (to as usize / 4).max(4096),
            hop: (512 * u64::from(to)).div_ceil(48000) as usize,
            headroom: if direction == Direction::Output {
                to.div_ceil(1000) as usize // 1 ms at the playback rate
            } else {
                0
            },
            ..Self::default()
        };
        Ok(())
    }

    pub fn send(&mut self, samples: &[f32]) {
        let before = self.queue.len();
        if let Some(c) = &mut self.converter {
            self.scratch.clear();
            c.process(samples, &mut self.scratch);
            self.queue.extend(&self.scratch);
        } else {
            self.queue.extend(samples);
        }
        self.stats.sent += (self.queue.len() - before) as u64;
        self.trim();
    }

    fn trim(&mut self) {
        if self.queue.len() > self.limit {
            // Trim the oldest frames. Leave a little headroom on playback
            // so slow drift doesn't cause a discontinuity every block.
            let excess = self.queue.len() - self.limit + self.headroom;
            self.queue.drain(..excess);
            self.stats.drops += 1;
            self.stats.dropped += excess as u64;
            if self.stats.primed {
                self.fade.discontinuity(self.headroom);
            }
        }
    }

    pub fn drain(&mut self, block: &mut Vec<f32>) {
        block.clear();
        block.extend(self.queue.drain(..));
    }

    pub fn render(&mut self, bytes: &mut [u8]) {
        let frames = bytes.as_chunks_mut::<4>().0;
        if frames.is_empty() {
            return;
        }
        // Leave a quantum or a full denoiser hop of slack after starting.
        // Even large graph quanta must fit twice within the playback limit.
        let prime = frames.len() + frames.len().max(self.hop);
        self.limit = (2 * prime).max(4 * self.hop);
        self.trim(); // The quantum may have shrunk since the last send.
        let ready = self.stats.primed || self.queue.len() >= prime;
        let n = if ready {
            frames.len().min(self.queue.len())
        } else {
            0
        };
        let primed = ready && n == frames.len();
        let underrun = self.stats.primed && !primed;
        if primed != self.stats.primed {
            if primed && self.stats.transitions > 0 {
                self.fade.discontinuity(self.headroom);
            }
            self.stats.transitions += 1;
            self.stats.primed = primed;
        }
        self.stats.rendered += n as u64;
        let (audio, silence) = frames.split_at_mut(n);
        for (frame, sample) in audio.iter_mut().zip(self.queue.drain(..n)) {
            let sample = if sample.is_finite() {
                sample.clamp(-1., 1.)
            } else {
                0.
            };
            *frame = self.fade.process(sample).to_le_bytes();
        }
        if underrun {
            self.fade.discontinuity(self.headroom);
        }
        for frame in silence {
            *frame = self.fade.process(0.).to_le_bytes();
        }
    }
}

pub fn enumerate() -> Result<Vec<Node>> {
    let session = Session::new()?;
    let mut nodes: Vec<_> = session
        .nodes
        .borrow()
        .values()
        .map(|n| (**n).clone())
        .collect();
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_waits_for_both_ports_in_either_order() {
        let source = (10, (1, false));
        let stream = (20, (2, true));
        for [first, second] in [[source, stream], [stream, source]] {
            let mut routes = Routes::default();
            routes.ports.insert(first.0, first.1);
            assert!(routes.ports_for(2, 1, true).is_empty());
            routes.ports.insert(second.0, second.1);
            assert_eq!(routes.ports_for(2, 1, true), [(10, 20)]);
            routes.links.insert(30, (10, 20));
            assert!(routes.ports_for(2, 1, true).is_empty());
            routes.links.remove(&30);
            assert_eq!(routes.ports_for(2, 1, true), [(10, 20)]);
        }
    }

    #[test]
    fn monitor_links_late_sink_ports_and_skips_only_exact_pairs() {
        let mut routes = Routes::default();
        routes.ports.extend([
            (10, (1, false)),
            (11, (1, true)),
            (20, (2, true)),
            (21, (2, false)),
            (31, (3, true)),
        ]);
        // Reverse links (e.g. sink monitor ports) are unrelated to playback.
        routes.links.insert(39, (10, 20));
        routes.links.insert(40, (21, 31));
        assert_eq!(routes.ports_for(2, 1, false), [(21, 11)]);
        routes.links.insert(41, (21, 11));
        assert!(routes.ports_for(2, 1, false).is_empty());
        routes.ports.insert(12, (1, true));
        assert_eq!(routes.ports_for(2, 1, false), [(21, 12)]);
        routes.links.remove(&41);
        assert_eq!(routes.ports_for(2, 1, false), [(21, 11), (21, 12)]);
    }

    #[test]
    fn route_count_tracks_capture_links_and_port_reuse() {
        let mut routes = Routes::default();
        routes.ports.extend([
            (10, (1, false)),
            (11, (1, false)),
            (20, (2, true)),
            (30, (3, true)),
        ]);
        routes
            .links
            .extend([(40, (10, 20)), (41, (11, 20)), (42, (10, 30))]);
        let channels = |r: &Routes| r.check_route(2, Direction::Input).unwrap();
        assert_eq!(channels(&routes), 2);
        routes.remove(11);
        routes.ports.insert(11, (4, false));
        assert_eq!(channels(&routes), 1);
        routes.remove(40);
        assert_eq!(channels(&routes), 0);
    }

    #[test]
    fn automatic_links_cannot_feed_back_through_virtual_nodes() {
        let mut routes = Routes::default();
        routes.virtual_devices.extend([1, 3]);
        routes.ports.extend([
            (10, (1, false)), // virtual mic
            (20, (2, true)),  // hardware capture stream
            (30, (3, true)),  // virtual sink
            (40, (4, false)), // monitor stream
        ]);
        routes.links.extend([(50, (10, 20)), (51, (40, 30))]);
        assert!(routes.check_route(2, Direction::Input).is_err());
        assert!(routes.check_route(4, Direction::Output).is_err());
        routes.remove(50);
        assert_eq!(routes.check_route(2, Direction::Input).unwrap(), 0);
        assert!(routes.check_route(4, Direction::Output).is_err());
        routes.remove(3);
        routes.remove(30);
        routes.ports.insert(30, (3, true));
        routes.links.insert(52, (40, 30));
        assert_eq!(routes.check_route(4, Direction::Output).unwrap(), 1);
    }

    #[test]
    fn feedback_is_consumed_once() {
        let feedback = Feedback::default();
        feedback.report_error(tr("mic_fallback").into());
        feedback.record_level(0.25);
        feedback.record_level(0.1);
        feedback.record_level(-0.);
        feedback.record_level(-0.5);
        feedback.record_level(f32::NAN);
        feedback.record_level(f32::INFINITY);
        feedback.mark_limited();
        assert_eq!(feedback.take_error().as_deref(), Some(tr("mic_fallback")));
        assert_eq!(feedback.take_error(), None);
        assert_eq!(feedback.take_level(), 0.25);
        assert_eq!(feedback.take_level(), 0.);
        assert!(feedback.take_limited());
        assert!(!feedback.take_limited());
        feedback.record_level(1.1);
        assert_eq!(feedback.take_level(), 1.);
    }

    #[test]
    fn target_checks_direction_and_expires_on_id_reuse() {
        let add = || {
            Rc::new(Node {
                name: "source".into(),
                label: "Mic".into(),
                input: true,
                virtual_node: false,
                monitor: false,
            })
        };
        let mut nodes = Nodes::from([(42, add())]);
        assert!(find_target(&nodes, "Mic", true).is_none());
        assert!(find_target(&nodes, "source", false).is_none());
        let original = find_target(&nodes, "source", true).unwrap();
        assert!(original.upgrade().is_some());
        nodes.remove(&42);
        nodes.insert(42, add());
        assert!(original.upgrade().is_none());
        assert!(find_target(&nodes, "source", true).is_some());
    }

    #[test]
    fn registry_filters_and_label_priority() {
        let parse = |class: &str, name: &str, description: &str, nick: &str| {
            Node::parse(|key| match key {
                "media.class" => Some(class),
                "node.name" => Some(name),
                "node.description" => Some(description),
                "node.nick" => Some(nick),
                _ => None,
            })
        };
        let source = parse("Audio/Source", "in", "Microphone", "Mic").unwrap();
        assert!(source.input);
        assert_eq!(source.label, "Microphone");
        let sink = parse("Audio/Sink", "out", " ", "Speakers").unwrap();
        assert!(!sink.input);
        assert_eq!(sink.label, "Speakers");
        assert_eq!(parse("Audio/Sink", "out", "", "").unwrap().label, "out");
        assert!(parse("Stream/Output/Audio", "player", "", "").is_none());
        assert!(parse("Audio/Source", "denoise-tray.mic1", "", "").is_none());
        assert!(parse("Audio/Source", "", "", "").is_none());
        let monitor = parse(
            "Audio/Source",
            "alsa_output.pci.analog-stereo.monitor",
            "Monitor of Built-in Audio",
            "",
        )
        .unwrap();
        assert!(monitor.input && monitor.monitor);
        assert!(
            !parse("Audio/Source", "alsa_input.usb", "Mic", "")
                .unwrap()
                .monitor
        );
    }

    #[test]
    fn monitor_ports_link_sink_outputs_into_the_capture_stream() {
        let mut routes = Routes::default();
        routes.ports.extend([
            (10, (1, false)), // sink monitor / output
            (11, (1, true)),  // sink playback input, unrelated
            (20, (2, true)),  // our capture stream
        ]);
        assert_eq!(routes.monitor_ports(2, 1), [(10, 20)]);
        routes.links.insert(30, (10, 20));
        assert!(routes.monitor_ports(2, 1).is_empty());
    }

    fn format(rate: u32) -> AudioInfoRaw {
        let mut info = AudioInfoRaw::new();
        info.set_format(AudioFormat::F32LE);
        info.set_channels(1);
        info.set_rate(rate);
        info
    }

    #[test]
    fn queues_convert_in_opposite_directions_and_reset_on_format_change() {
        for (direction, from, to) in [
            (Direction::Input, 4410, 4800),
            (Direction::Output, 4800, 4410),
        ] {
            let mut q = AudioQueue::default();
            q.configure(&format(44100), direction).unwrap();
            for chunk in vec![0.25; from].chunks(137) {
                q.send(chunk);
            }
            let mut tail = Vec::new();
            q.converter.as_mut().unwrap().flush(&mut tail);
            assert!((q.queue.len() + tail.len()).abs_diff(to) <= 1);
            assert!((q.queue[256] - 0.25).abs() < 0.001);
            q.configure(&format(48000), direction).unwrap();
            assert!(q.converter.is_none());
            assert!(q.queue.is_empty());
            q.send(&[0.5, -0.25]);
            assert_eq!(q.recorded(), [0.5, -0.25]);
        }
    }

    #[test]
    fn invalid_format_is_rejected() {
        let mut q = AudioQueue::default();
        let mut info = format(0);
        assert!(q.configure(&info, Direction::Input).is_err());
        info.set_rate(48000);
        info.set_channels(2);
        assert!(q.configure(&info, Direction::Input).is_err());
        info.set_channels(1);
        info.set_format(AudioFormat::S16LE);
        assert!(q.configure(&info, Direction::Output).is_err());
    }

    #[test]
    fn monitor_drift_stays_bounded_and_counts_only_rendered_frames() {
        let mut q = AudioQueue::default();
        q.configure(&format(48000), Direction::Output).unwrap();
        let mut buf = [0; 4 * 480];
        q.render(&mut buf);
        for _ in 0..2000 {
            q.send(&[0.25; 481]);
            q.render(&mut buf);
            assert!(q.queue.len() <= q.limit);
        }
        assert!(q.stats.primed && q.stats.drops > 0);
        assert_eq!(q.stats.transitions, 1);
        assert_eq!(q.stats.sent, 2000 * 481);
        assert_eq!(q.stats.rendered, 1998 * 480);
        assert_eq!(
            q.stats.sent,
            q.stats.rendered + q.stats.dropped + q.queue.len() as u64
        );

        for _ in 0..5 {
            q.render(&mut buf);
        }
        assert!(!q.stats.primed);
        let rendered = q.stats.rendered;
        q.send(&[0.5; 480]);
        q.render(&mut buf);
        assert_eq!(q.stats.rendered, rendered);
        assert_eq!(buf, [0; 4 * 480]);
        q.send(&[0.5; 960]);
        q.render(&mut buf);
        assert_eq!(q.stats.rendered, rendered + 480);
        assert_eq!(q.stats.transitions, 3);
    }

    #[test]
    fn monitor_keeps_a_full_model_hop_at_high_device_rates() {
        let mut q = AudioQueue::default();
        q.configure(&format(192000), Direction::Output).unwrap();
        let mut buf = [0; 4 * 128];
        // One 512-sample hop at 48 kHz spans 16 device callbacks at 192 kHz.
        // The resampler retains a few samples, so the first hop can't safely
        // start playback on its own.
        for _ in 0..8 {
            q.send(&[0.25; 512]);
            for _ in 0..16 {
                q.render(&mut buf);
            }
        }
        assert_eq!(q.stats.transitions, 1);
        assert_eq!(q.stats.rendered, 7 * 2048);
        assert_eq!(q.stats.drops, 0);
    }

    #[test]
    fn monitor_smooths_starvation_recovery_and_drops_across_short_callbacks() {
        let mut q = AudioQueue::default();
        q.configure(&format(48000), Direction::Output).unwrap();
        q.send(&[0.75; 1024]);
        q.render(&mut [0; 4 * 512]);
        q.render(&mut [0; 4 * 512]);

        let transition = |q: &mut AudioQueue, from: f32, to: f32| {
            let mut buf = [0; 4 * 48];
            for part in buf.chunks_mut(4 * 24) {
                q.render(part);
            }
            let mut previous = from;
            for frame in buf.as_chunks::<4>().0 {
                let sample = f32::from_le_bytes(*frame);
                assert!((sample - previous).abs() <= 0.032);
                previous = sample;
            }
            assert_eq!(previous, to);
        };
        transition(&mut q, 0.75, 0.);
        assert_eq!(q.stats.rendered, 1024);
        q.send(&[-0.75; 1024]);
        transition(&mut q, 0., -0.75);
        q.send(&[0.75; 2048]);
        transition(&mut q, -0.75, 0.75);
        assert_eq!(q.stats.drops, 1);
        assert_eq!(q.stats.transitions, 3);
    }

    #[test]
    fn monitor_can_prime_above_the_initial_queue_limit() {
        let mut q = AudioQueue::default();
        q.configure(&format(48000), Direction::Output).unwrap();
        let mut buf = vec![0; 4 * 16384];
        q.render(&mut buf);
        q.send(&vec![0.5; 32768]);
        q.render(&mut buf);
        assert_eq!(q.stats.rendered, 16384);
        assert_eq!(q.stats.drops, 0);
        // A smaller callback should play recent audio without waiting for
        // the next send to discard the old backlog.
        q.render(&mut buf[..4 * 480]);
        assert_eq!(q.stats.drops, 1);
        assert!(q.queue.len() < q.limit);
        assert_eq!(q.stats.rendered, 16384 + 480);
    }

    #[test]
    fn activity_expires_without_ui_polling() {
        let mut feedback = Feedback::default();
        assert!(!feedback.active(2));
        feedback.mark_active(2);
        assert!(feedback.active(2));
        assert!(!feedback.active(1));
        feedback.epoch -= Duration::from_millis(251);
        assert!(!feedback.active(2));
        feedback.mark_active(2);
        feedback.clear_activity(2);
        assert!(!feedback.active(2));
    }

    #[test]
    fn live_gain_is_bounded_and_converts_db_to_linear_amplitude() {
        let feedback = Feedback::default();
        assert_eq!(feedback.gain(), 1.);
        for db in [6., 12.] {
            feedback.set_gain(db);
            assert!((feedback.gain() - 1.9952623).abs() < 1e-6);
            feedback.set_gain(-db);
            assert!((feedback.gain() - 0.5011872).abs() < 1e-6);
        }
        for db in [0., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            feedback.set_gain(db);
            assert_eq!(feedback.gain(), 1.);
        }
    }

    #[test]
    fn monitor_primes_and_clips_only_at_playback() {
        let mut q = AudioQueue::default();
        q.configure(&format(48000), Direction::Output).unwrap();
        q.send(&[1.5, -1.5]);
        let mut buf = [1; 8];
        q.render(&mut buf);
        assert_eq!(buf, [0; 8]);
        assert_eq!(q.recorded(), [1.5, -1.5]);
        q.send(&[0.; 512]);
        q.render(&mut buf);
        assert_eq!(
            buf,
            [1f32.to_le_bytes(), (-1f32).to_le_bytes()]
                .concat()
                .as_slice()
        );
    }
}
