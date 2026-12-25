//! The application state machine. [`Session::handle`] is pure; [`run`] performs effects.

use crate::{
    live, ports::prepare, Audio, Cable, Cables, ChannelLink, Device, Devices, Error, LiveConfig,
    LiveControl, LiveFrame, Model, ModelId, Monitor, Overview, Param, Ports, Settings, Track,
};
use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
};

pub type JobId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Loading,
    Denoising,
    Saving,
    /// Reading a model file.
    Inspecting,
    /// Processing the microphone.
    Live,
}

/// The job in flight. There is at most one.
#[derive(Clone, Debug, PartialEq)]
pub struct Busy {
    id: JobId,
    pub task: Task,
    pub progress: f32,
}

#[derive(Clone, Debug)]
pub enum Event {
    Load(PathBuf),
    Save(PathBuf),
    Denoise,
    StartLive,
    /// Cancels a denoise, or ends a live run and keeps its take.
    Stop,
    Clear,
    /// Sets a parameter from a fraction of its range.
    SetParam(Param, f32),
    SetPitchFilter(bool),
    SetPhaseCompensation(bool),
    SetLink(ChannelLink),
    SetEqBand(usize, f32),
    SetEqEnabled(bool),
    SetLowCut(bool),
    SetModel(ModelId),
    /// Adds a model file to the list and selects it.
    AddModel(PathBuf),
    /// Restores every parameter but keeps the model.
    ResetSettings,
    SetMonitor(Monitor),
    SetInput(Device),
    SetOutput(Device),
    Devices(Result<Devices, Error>),
    /// Creates or removes a virtual cable.
    SwitchCable(Cable, bool),
    /// Sends the output to the virtual microphone, or takes the input from the
    /// virtual speaker.
    ConnectCable(Cable, bool),
    /// Snapshot tagged by [`Session::begin_cable_query`].
    Cables(u64, Result<Cables, Error>),
    /// Completion of the in-flight switch.
    CablesSwitched(Result<Cables, Error>),
    Job(JobId, JobEvent),
}

#[derive(Clone, Debug)]
pub enum JobEvent {
    Progress(f32),
    Live(LiveFrame),
    Loaded(Track),
    Denoised(Track),
    /// The recording of a finished live run.
    Take {
        input: Track,
        output: Track,
        settings: Box<Settings>,
        error: Option<Error>,
    },
    Inspected(Model),
    Saved,
    Failed(Error),
}

/// Work for the shell. The jobs run off the UI thread and report back through
/// [`Event::Job`].
#[derive(Clone, Debug)]
pub enum Effect {
    Load(JobId, PathBuf),
    Denoise(JobId, Audio, Settings),
    Save(JobId, PathBuf, Audio),
    Inspect(JobId, PathBuf),
    Live(JobId, LiveConfig),
    /// Make [`Job::cancelled`] return true for the current job.
    Stop,
    /// Send to the [`Job::control`] of the current job.
    Control(LiveControl),
    /// Ask the [`CableHost`](crate::CableHost), off the UI thread, and answer with
    /// [`Event::CablesSwitched`]. This can happen during a job.
    SwitchCable(Cable, bool),
}

impl Effect {
    /// The job to start, or `None` for a message to the current one.
    pub fn job(&self) -> Option<JobId> {
        match self {
            Self::Load(id, _)
            | Self::Denoise(id, ..)
            | Self::Save(id, ..)
            | Self::Inspect(id, _)
            | Self::Live(id, _) => Some(*id),
            Self::Stop | Self::Control(_) | Self::SwitchCable(..) => None,
        }
    }
}

/// The scrolling view of a live run.
#[derive(Clone, Debug)]
pub struct Scope {
    pub input: Overview,
    pub output: Overview,
    pub last: LiveFrame,
    /// Whether any audio was lost since the start.
    pub dropped: bool,
}

pub struct Session {
    models: Vec<Model>,
    settings: Settings,
    name: String,
    source: Option<Track>,
    /// The result and the settings that produced it.
    result: Option<(Track, Settings)>,
    pending: Option<Pending>,
    scope: Option<Scope>,
    monitor: Monitor,
    devices: Devices,
    input: Device,
    output: Device,
    cables: Cables,
    /// Whether to use each cable while it exists.
    send_to_microphone: bool,
    take_from_speaker: bool,
    /// Whether a cable is being created or removed.
    switching: bool,
    cable_generation: u64,
    cable_error: Option<String>,
    busy: Option<Busy>,
    notice: Option<String>,
    last_id: JobId,
}

/// What to remember once the running job succeeds.
enum Pending {
    Name(String),
    Settings(Settings),
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

impl Session {
    /// Starts with the first model selected.
    ///
    /// # Panics
    ///
    /// If there are no models.
    pub fn new(models: Vec<Model>) -> Self {
        let first = models.first().expect("at least one model");
        Self {
            settings: Settings::new(first.id.clone()),
            models,
            name: String::new(),
            source: None,
            result: None,
            pending: None,
            scope: None,
            monitor: Monitor::Off,
            devices: Devices::default().with_default(),
            input: Device::default(),
            output: Device::default(),
            cables: Cables::default(),
            send_to_microphone: false,
            take_from_speaker: false,
            switching: false,
            cable_generation: 0,
            cable_error: None,
            busy: None,
            notice: None,
            last_id: 0,
        }
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    /// The selected model.
    pub fn model(&self) -> &Model {
        self.models
            .iter()
            .find(|m| m.id == self.settings.model)
            .expect("the selected model is always listed")
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Name of the source, empty when there is none.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> Option<&Track> {
        self.source.as_ref()
    }

    pub fn result(&self) -> Option<&Track> {
        self.result.as_ref().map(|(track, _)| track)
    }

    /// Present only while live.
    pub fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    pub fn monitor(&self) -> Monitor {
        self.monitor
    }

    /// Choices for input and output, starting with the system default.
    pub fn devices(&self) -> &Devices {
        &self.devices
    }

    /// Where the signal comes from: the virtual speaker, or the chosen microphone.
    pub fn input(&self) -> &Device {
        match &self.cables.speaker {
            Some(speaker) if self.take_from_speaker => speaker,
            _ => &self.input,
        }
    }

    pub fn output(&self) -> &Device {
        &self.output
    }

    pub fn cables(&self) -> &Cables {
        &self.cables
    }

    /// Only the newest status query may update the cables. A switch also
    /// invalidates queries issued before it started or while it was running.
    pub fn begin_cable_query(&mut self) -> u64 {
        self.cable_generation += 1;
        self.cable_generation
    }

    /// Why the last cable operation failed.
    pub fn cable_error(&self) -> Option<&str> {
        self.cable_error.as_deref()
    }

    /// Whether a cable exists and is in use.
    pub fn is_connected(&self, cable: Cable) -> bool {
        self.cables.get(cable).is_some()
            && match cable {
                Cable::Microphone => self.send_to_microphone,
                Cable::Speaker => self.take_from_speaker,
            }
    }

    /// Whether a cable can be created or removed. A live run may be using it, so then
    /// it can only be created.
    pub fn can_switch(&self, cable: Cable) -> bool {
        let ready = !self.switching && !self.cables.server.is_empty();
        ready && !(self.is_live() && self.cables.get(cable).is_some())
    }

    /// Whether a cable can be connected or disconnected. The input is fixed while live.
    pub fn can_connect(&self, cable: Cable) -> bool {
        self.cables.get(cable).is_some() && !(self.is_live() && cable == Cable::Speaker)
    }

    /// Where a live run sends its output for other applications.
    fn cable_output(&self) -> Option<Device> {
        let connected = self.is_connected(Cable::Microphone);
        self.cables.microphone.clone().filter(|_| connected)
    }

    pub fn busy(&self) -> Option<&Busy> {
        self.busy.as_ref()
    }

    pub fn is_live(&self) -> bool {
        self.scope.is_some()
    }

    /// The outcome of the last operation, for display.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Whether the settings changed since the result was produced.
    pub fn is_stale(&self) -> bool {
        matches!(&self.result, Some((_, used)) if *used != self.settings)
    }

    pub fn can_start_live(&self) -> bool {
        self.busy.is_none() && !self.switching
    }

    pub fn can_denoise(&self) -> bool {
        self.busy.is_none() && self.source.is_some()
    }

    pub fn can_save(&self) -> bool {
        self.busy.is_none() && self.result.is_some()
    }

    pub fn can_stop(&self) -> bool {
        matches!(&self.busy, Some(b) if matches!(b.task, Task::Denoising | Task::Live))
    }

    fn start(&mut self, task: Task) -> JobId {
        self.last_id += 1;
        self.notice = None;
        self.busy = Some(Busy {
            id: self.last_id,
            task,
            progress: 0.0,
        });
        self.last_id
    }

    /// Applies an event and returns the work it requires, if any.
    pub fn handle(&mut self, event: Event) -> Option<Effect> {
        let before = self.is_live().then(|| self.settings.clone());
        let cable = self.cable_output();
        let monitor = self.monitor;
        let was_speaker = self.take_from_speaker;
        let effect = self.apply(event);
        // A vanished live input cannot be replaced in-place. End and keep the take.
        if before.is_some() && self.is_live() && was_speaker && !self.take_from_speaker {
            return Some(Effect::Stop);
        }
        match before {
            // A running stream follows every change to the settings.
            Some(before) if effect.is_none() && self.is_live() && before != self.settings => Some(
                Effect::Control(LiveControl::Settings(Box::new(self.settings.clone()))),
            ),
            Some(_) if effect.is_none() && self.is_live() && monitor != self.monitor => {
                Some(Effect::Control(LiveControl::Monitor(self.monitor)))
            }
            Some(_) if effect.is_none() && self.is_live() && cable != self.cable_output() => {
                Some(Effect::Control(LiveControl::Cable(self.cable_output())))
            }
            _ => effect,
        }
    }

    fn apply(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Load(path) if self.busy.is_none() => {
                self.pending = Some(Pending::Name(file_name(&path)));
                return Some(Effect::Load(self.start(Task::Loading), path));
            }
            Event::Denoise if self.can_denoise() => {
                let audio = self.source.as_ref()?.audio.clone();
                self.pending = Some(Pending::Settings(self.settings.clone()));
                let id = self.start(Task::Denoising);
                return Some(Effect::Denoise(id, audio, self.settings.clone()));
            }
            Event::Save(path) if self.can_save() => {
                let audio = self.result()?.audio.clone();
                return Some(Effect::Save(self.start(Task::Saving), path, audio));
            }
            Event::AddModel(path) if self.busy.is_none() => {
                return Some(Effect::Inspect(self.start(Task::Inspecting), path));
            }
            Event::StartLive if self.can_start_live() => {
                self.scope = Some(Scope {
                    input: Overview::silent(),
                    output: Overview::silent(),
                    last: LiveFrame::default(),
                    dropped: false,
                });
                let config = LiveConfig {
                    input: self.input().clone(),
                    output: self.output.clone(),
                    monitor: self.monitor,
                    cable: self.cable_output(),
                    settings: self.settings.clone(),
                };
                return Some(Effect::Live(self.start(Task::Live), config));
            }
            Event::Stop if self.can_stop() => {
                // A live job stays busy until it hands over its take.
                if !self.is_live() {
                    self.busy = None;
                    self.pending = None;
                    self.notice = Some("Cancelled".into());
                }
                return Some(Effect::Stop);
            }
            Event::Clear if self.busy.is_none() => {
                self.name.clear();
                self.source = None;
                self.result = None;
                self.notice = None;
            }
            // Guards above failed: the action is not available right now.
            Event::Load(_)
            | Event::Denoise
            | Event::Save(_)
            | Event::AddModel(_)
            | Event::StartLive
            | Event::Stop
            | Event::Clear => {}
            Event::SetParam(param, fraction) => self.settings.set_fraction(param, fraction),
            Event::SetPitchFilter(on) => self.settings.pitch_filter = on,
            Event::SetPhaseCompensation(on) => self.settings.phase_compensation = on,
            Event::SetLink(link) => self.settings.link = link,
            Event::SetEqBand(band, fraction) => self.settings.eq.set_fraction(band, fraction),
            Event::SetEqEnabled(on) => self.settings.eq.enabled = on,
            Event::SetLowCut(on) => self.settings.eq.low_cut = on,
            Event::SetModel(id) => match self.models.iter().find(|m| m.id == id) {
                Some(Model {
                    unavailable: Some(reason),
                    ..
                }) => self.notice = Some(reason.clone()),
                Some(_) => {
                    self.notice = None;
                    self.settings.model = id;
                }
                None => {}
            },
            Event::ResetSettings => {
                self.settings = Settings::new(self.settings.model.clone());
            }
            Event::SetMonitor(monitor) => {
                self.monitor = monitor;
                if self.is_live() {
                    return Some(Effect::Control(LiveControl::Monitor(monitor)));
                }
            }
            // Devices are fixed while a stream is open.
            Event::SetInput(device) if !self.is_live() => {
                self.input = device;
                self.take_from_speaker(false);
            }
            Event::SetOutput(device) if !self.is_live() => self.output = device,
            Event::SetInput(_) | Event::SetOutput(_) => {}
            Event::Devices(Ok(devices)) => {
                let missing = |list: &[Device], d: &Device| {
                    d.id.is_some() && !list.iter().any(|other| other.id == d.id)
                };
                if !self.is_live() {
                    if missing(&devices.inputs, &self.input) {
                        self.input = Device::default();
                    }
                    if missing(&devices.outputs, &self.output) {
                        self.output = Device::default();
                    }
                }
                self.devices = devices.with_default();
            }
            Event::Devices(Err(error)) => self.notice = Some(error.to_string()),
            Event::SwitchCable(cable, on) if self.can_switch(cable) => {
                self.cable_generation += 1;
                self.switching = true;
                self.cable_error = None;
                return Some(Effect::SwitchCable(cable, on));
            }
            Event::ConnectCable(cable, on) if self.can_connect(cable) => match cable {
                Cable::Microphone => self.send_to_microphone = on,
                Cable::Speaker => self.take_from_speaker(on),
            },
            Event::SwitchCable(..) | Event::ConnectCable(..) => {}
            Event::Cables(generation, _)
                if self.switching || generation != self.cable_generation => {}
            Event::CablesSwitched(_) if !self.switching => {}
            Event::Cables(_, cables) | Event::CablesSwitched(cables) => {
                if self.switching {
                    self.cable_generation += 1;
                    self.switching = false;
                }
                match cables {
                    Ok(cables) => {
                        self.cables = cables;
                        self.cable_error = None;
                        if self.cables.speaker.is_none() {
                            self.take_from_speaker(false);
                        }
                    }
                    Err(error) => self.cable_error = Some(error.to_string()),
                }
            }
            Event::Job(id, event) => self.job(id, event),
        }
        None
    }

    /// Sound that goes into the virtual speaker is heard only through this application,
    /// so listening follows. It also must not stay on for a microphone, which could
    /// feed back.
    fn take_from_speaker(&mut self, on: bool) {
        if self.take_from_speaker != on {
            self.take_from_speaker = on;
            self.monitor = if on { Monitor::Output } else { Monitor::Off };
        }
    }

    fn job(&mut self, id: JobId, event: JobEvent) {
        // Late messages from a cancelled job must not change anything.
        let Some(busy) = self.busy.as_mut().filter(|b| b.id == id) else {
            return;
        };
        match event {
            JobEvent::Progress(p) => {
                busy.progress = p.clamp(0.0, 1.0);
                return;
            }
            JobEvent::Live(frame) => {
                if let Some(scope) = &mut self.scope {
                    scope.input.push(frame.input.0, frame.input.1);
                    scope.output.push(frame.output.0, frame.output.1);
                    scope.dropped |= frame.dropped;
                    scope.last = frame;
                }
                return;
            }
            _ => {}
        }
        self.busy = None;
        self.scope = None;
        match (event, self.pending.take()) {
            (JobEvent::Loaded(track), Some(Pending::Name(name))) => {
                self.name = name;
                self.source = Some(track);
                self.result = None;
            }
            (JobEvent::Denoised(track), Some(Pending::Settings(used))) => {
                self.result = Some((track, used));
            }
            (
                JobEvent::Take {
                    input,
                    output,
                    settings,
                    error,
                },
                _,
            ) => {
                self.name = "live-take.wav".into();
                self.source = Some(input);
                self.result = Some((output, *settings));
                self.notice = Some(match error {
                    Some(error) => format!("{error}. Partial take recorded; you can save it."),
                    None => "Take recorded. Save it or process it again.".into(),
                });
            }
            (JobEvent::Inspected(model), _) => {
                self.settings.model = model.id.clone();
                self.models.retain(|m| m.id != model.id);
                self.models.push(model);
            }
            (JobEvent::Saved, _) => self.notice = Some("Saved".into()),
            (JobEvent::Failed(error), _) => self.notice = Some(error.to_string()),
            _ => {}
        }
    }
}

/// How a running effect talks to the application.
pub struct Job<'a> {
    pub emit: &'a mut dyn FnMut(JobEvent),
    pub cancelled: &'a dyn Fn() -> bool,
    pub control: &'a Receiver<LiveControl>,
}

/// Performs the job of an effect synchronously and emits its final event last.
pub fn run(effect: Effect, ports: &Ports, mut job: Job<'_>) {
    let outcome = match effect {
        Effect::Load(_, path) => ports
            .store
            .load(&path)
            .map(|audio| JobEvent::Loaded(Track::new(audio))),
        Effect::Save(_, path, audio) => ports.store.save(&path, &audio).map(|()| JobEvent::Saved),
        Effect::Inspect(_, path) => ports.denoiser.inspect(&path).map(JobEvent::Inspected),
        Effect::Denoise(_, audio, settings) => denoise(&audio, &settings, ports, &mut job),
        Effect::Live(_, config) => live::live(config, ports, &mut job),
        Effect::Stop | Effect::Control(_) | Effect::SwitchCable(..) => return,
    };
    (job.emit)(outcome.unwrap_or_else(JobEvent::Failed));
}

fn denoise(
    audio: &Audio,
    settings: &Settings,
    ports: &Ports,
    job: &mut Job<'_>,
) -> Result<JobEvent, Error> {
    let mut last = 0.0;
    let mut progress = |p: f32| {
        if (job.cancelled)() {
            return ControlFlow::Break(());
        }
        if p - last >= 0.01 {
            last = p;
            (job.emit)(JobEvent::Progress(p));
        }
        ControlFlow::Continue(())
    };
    let input = prepare(audio, settings.get(Param::InputGain), &settings.eq);
    let output = ports.denoiser.denoise(&input, settings, &mut progress)?;
    let output = output.with_gain_db(settings.get(Param::OutputGain));
    Ok(JobEvent::Denoised(Track::new(output)))
}
