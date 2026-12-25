//! Drives the core end to end with in-memory adapters.

use gui_core::*;
use std::{
    cell::Cell,
    path::Path,
    sync::{mpsc, Arc, Mutex},
};

const HALF: ModelId = ModelId::BuiltIn("half");
const MUTE: ModelId = ModelId::BuiltIn("mute");
const DELAY: usize = 700;

/// Scales the signal: by one half, or to silence.
#[derive(Default)]
struct Fake {
    monitor_resets: Mutex<Vec<usize>>,
    /// The cable and how many samples it got, per block.
    sent: Mutex<Vec<Option<(Device, usize)>>>,
}

struct Scale {
    factor: f32,
    held: Vec<f32>,
}

fn factor(settings: &Settings) -> f32 {
    if settings.model == HALF {
        0.5
    } else {
        0.0
    }
}

impl DenoiseStream for Scale {
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<(), Error> {
        self.held.extend(input.iter().map(|s| s * self.factor));
        let ready = self.held.len().saturating_sub(DELAY);
        output.extend(self.held.drain(..ready));
        Ok(())
    }
    fn finish(&mut self, output: &mut Vec<f32>) -> Result<(), Error> {
        output.append(&mut self.held);
        Ok(())
    }
    fn update(&mut self, _: &Settings) -> bool {
        true
    }
    fn latency_samples(&self) -> usize {
        DELAY
    }
    fn speech(&self) -> Option<f32> {
        None
    }
}

fn model(id: ModelId, unavailable: Option<String>) -> Model {
    Model {
        id,
        name: "fake".into(),
        summary: String::new(),
        tunable: true,
        unavailable,
    }
}

impl Denoiser for Fake {
    fn models(&self) -> Vec<Model> {
        vec![
            model(HALF, None),
            model(MUTE, None),
            model(ModelId::BuiltIn("broken"), Some("needs a runtime".into())),
        ]
    }
    fn inspect(&self, path: &Path) -> Result<Model, Error> {
        Ok(model(ModelId::File(path.into()), None))
    }
    fn denoise(&self, a: &Audio, s: &Settings, p: Progress<'_>) -> Result<Audio, Error> {
        if p(0.5).is_break() {
            return Err(Error::Cancelled);
        }
        let scale = |c: &Vec<f32>| c.iter().map(|x| x * factor(s)).collect();
        Audio::new(a.rate(), a.channels().iter().map(scale).collect())
    }
    fn open(&self, settings: &Settings) -> Result<Box<dyn DenoiseStream>, Error> {
        Ok(Box::new(Scale {
            factor: factor(settings),
            held: Vec::new(),
        }))
    }
}

impl AudioStore for Fake {
    fn load(&self, path: &Path) -> Result<Audio, Error> {
        if path.ends_with("missing.wav") {
            return Err(Error::Io("no such file".into()));
        }
        Audio::new(48_000, vec![vec![0.8; 960]])
    }
    fn save(&self, _: &Path, _: &Audio) -> Result<(), Error> {
        Ok(())
    }
}

impl LiveHost for Fake {
    fn devices(&self) -> Result<Devices, Error> {
        Ok(Devices::default())
    }
    /// Sends blocks of an odd size, like real hardware.
    fn capture(&self, _: &Device, _: &Device, on_block: OnBlock<'_>) -> Result<(), Error> {
        loop {
            let mut play = Playback::default();
            let flow = on_block(&[0.4; 441], &mut play, false)?;
            if play.reset_listen {
                self.monitor_resets.lock().unwrap().push(play.listen.len());
            }
            let sent = play.cable_to.map(|to| (to, play.cable.len()));
            self.sent.lock().unwrap().push(sent);
            if flow.is_break() {
                return Ok(());
            }
        }
    }
}

impl CableHost for Fake {
    fn cables(&self) -> Result<Cables, Error> {
        Ok(cables(false, false))
    }
    fn switch(&self, _: Cable, _: bool) -> Result<Cables, Error> {
        self.cables()
    }
}

fn device(id: &str) -> Device {
    Device {
        id: Some(id.into()),
        name: id.into(),
    }
}

fn cables(microphone: bool, speaker: bool) -> Cables {
    Cables {
        server: "test".into(),
        microphone: microphone.then(|| device("feed")),
        speaker: speaker.then(|| device("speaker")),
    }
}

fn ports() -> Ports {
    Ports {
        denoiser: Arc::new(Fake::default()),
        store: Arc::new(Fake::default()),
        host: Arc::new(Fake::default()),
        cables: Arc::new(Fake::default()),
    }
}

fn session() -> Session {
    Session::new(Fake::default().models())
}

/// Runs an event and its job to completion.
fn drive(session: &mut Session, event: Event) {
    if let Some(effect) = session.handle(event) {
        let id = effect.job().unwrap();
        let (_sender, control) = mpsc::channel();
        let mut events = Vec::new();
        run(
            effect,
            &ports(),
            Job {
                emit: &mut |e| events.push(e),
                cancelled: &|| false,
                control: &control,
            },
        );
        for event in events {
            session.handle(Event::Job(id, event));
        }
    }
}

fn first_sample(track: Option<&Track>) -> f32 {
    track.unwrap().audio.channels()[0][0]
}

#[test]
fn load_denoise_save_flow() {
    let mut s = session();
    assert!(s.handle(Event::Denoise).is_none());
    drive(&mut s, Event::Load("dir/voice.wav".into()));
    assert_eq!(s.name(), "voice.wav");
    assert!(!s.can_save());

    drive(&mut s, Event::Denoise);
    assert!((first_sample(s.result()) - 0.4).abs() < 1e-6);
    assert!(!s.is_stale());

    s.handle(Event::SetEqBand(1, 0.75));
    assert!(s.is_stale());
    drive(&mut s, Event::Save("out.wav".into()));
    assert_eq!(s.notice(), Some("Saved"));
}

#[test]
fn gain_and_equalizer_reach_the_model() {
    let mut s = session();
    drive(&mut s, Event::Load("a.wav".into()));
    s.handle(Event::SetParam(Param::InputGain, 0.375)); // -6 dB
    s.handle(Event::SetParam(Param::OutputGain, 0.625)); // +6 dB
    drive(&mut s, Event::Denoise);
    assert!((first_sample(s.result()) - 0.4).abs() < 1e-4);

    // A constant signal is pure DC, which the low cut removes.
    s.handle(Event::SetLowCut(true));
    drive(&mut s, Event::Denoise);
    let result = &s.result().unwrap().audio;
    assert!(result.channels()[0][959].abs() < 0.1);
}

#[test]
fn stopping_a_denoise_ignores_its_late_result() {
    let mut s = session();
    drive(&mut s, Event::Load("a.wav".into()));
    let old = s.handle(Event::Denoise).unwrap().job().unwrap();
    assert!(matches!(s.handle(Event::Stop), Some(Effect::Stop)));
    s.handle(Event::Denoise);
    let track = s.source().unwrap().clone();
    s.handle(Event::Job(old, JobEvent::Denoised(track)));
    assert!(s.result().is_none());
    assert!(s.busy().is_some());
}

#[test]
fn a_failed_load_keeps_the_previous_track() {
    let mut s = session();
    drive(&mut s, Event::Load("a.wav".into()));
    drive(&mut s, Event::Load("missing.wav".into()));
    assert_eq!(s.name(), "a.wav");
    assert_eq!(s.notice(), Some("no such file"));
    assert!(s.can_denoise());
}

#[test]
fn models_can_be_added_and_unavailable_ones_explain_themselves() {
    let mut s = session();
    s.handle(Event::SetModel(ModelId::BuiltIn("broken")));
    assert_eq!(s.model().id, HALF);
    assert_eq!(s.notice(), Some("needs a runtime"));

    drive(&mut s, Event::AddModel("mine.rnn".into()));
    drive(&mut s, Event::AddModel("mine.rnn".into()));
    assert_eq!(s.model().id, ModelId::File("mine.rnn".into()));
    assert_eq!(s.models().len(), 4);

    s.handle(Event::SetPitchFilter(false));
    s.handle(Event::ResetSettings);
    assert!(s.settings().pitch_filter);
    assert_eq!(s.model().id, ModelId::File("mine.rnn".into()));
}

#[test]
fn unplugged_devices_fall_back_to_the_default() {
    let mut s = session();
    let mic = Device {
        id: Some("usb".into()),
        name: "USB".into(),
    };
    let devices = Devices {
        inputs: vec![mic.clone()],
        outputs: vec![],
    };
    s.handle(Event::Devices(Ok(devices.clone())));
    s.handle(Event::SetInput(mic.clone()));
    s.handle(Event::Devices(Ok(devices)));
    assert_eq!(s.input(), &mic);
    s.handle(Event::Devices(Ok(Devices::default())));
    assert_eq!(s.input(), &Device::default());
}

#[test]
fn live_changes_apply_in_place_and_the_take_stays_aligned() {
    let mut s = session();
    let effect = s.handle(Event::StartLive).unwrap();
    let id = effect.job().unwrap();
    let (sender, control) = mpsc::channel();

    // Switch models half way through, exactly as the shell would.
    let frames = Cell::new(0);
    let mut events = Vec::new();
    run(
        effect,
        &ports(),
        Job {
            emit: &mut |e| {
                if matches!(e, JobEvent::Live(_)) {
                    frames.set(frames.get() + 1);
                }
                if frames.get() == 10 {
                    if let Some(Effect::Control(c)) = s.handle(Event::SetModel(MUTE)) {
                        sender.send(c).unwrap();
                    }
                }
                events.push(e);
            },
            cancelled: &|| frames.get() >= 20,
            control: &control,
        },
    );
    let Some(JobEvent::Live(first)) = events.first() else {
        panic!("no live frames")
    };
    assert!((first.input.0 - 0.4).abs() < 1e-6);
    assert!((first.output.0 - 0.2).abs() < 1e-6);
    assert!((first.latency_ms - DELAY as f32 / 48.0).abs() < 1e-3);

    for event in events {
        s.handle(Event::Job(id, event));
    }
    assert!(!s.is_live());
    let (input, output) = (&s.source().unwrap().audio, &s.result().unwrap().audio);
    assert_eq!(input.frames(), output.frames());
    let output = &output.channels()[0];
    assert_eq!((output[0], output[output.len() - 1]), (0.2, 0.0));
    // One clean switch, with nothing missing or duplicated around it.
    let switch = output.iter().position(|&s| s == 0.0).unwrap();
    assert!(output[switch..].iter().all(|&s| s == 0.0));
    assert_eq!(s.settings().model, MUTE);
    assert!(!s.is_stale());
}

#[test]
fn live_gain_changes_ramp_even_when_the_model_holds_the_output_until_stop() {
    for param in [Param::InputGain, Param::OutputGain] {
        let mut s = session();
        let effect = s.handle(Event::StartLive).unwrap();
        let id = effect.job().unwrap();
        let (sender, control) = mpsc::channel();
        let mut settings = s.settings().clone();
        settings.set(param, 6.0);
        sender
            .send(LiveControl::Settings(Box::new(settings)))
            .unwrap();
        run(
            effect,
            &ports(),
            Job {
                emit: &mut |e| {
                    s.handle(Event::Job(id, e));
                },
                cancelled: &|| true,
                control: &control,
            },
        );
        let out = &s.result().unwrap().audio.channels()[0];
        assert!((out[0] - 0.2).abs() < 0.001);
        assert!(out[..240].windows(2).all(|pair| pair[0] < pair[1]));
        assert!(out[239] > 0.39);
        assert_eq!(out[239], out[440]);
    }
}

#[test]
fn changing_or_disabling_listen_discards_the_monitor_queue() {
    let mut s = session();
    s.handle(Event::SetMonitor(Monitor::Input));
    let effect = s.handle(Event::StartLive).unwrap();
    let host = Arc::new(Fake::default());
    let (sender, control) = mpsc::channel();
    let mut changes = [Monitor::Output, Monitor::Output, Monitor::Off].into_iter();
    run(
        effect,
        &Ports {
            host: host.clone(),
            ..ports()
        },
        Job {
            emit: &mut |_| {
                if let Some(m) = changes.next() {
                    sender.send(LiveControl::Monitor(m)).unwrap();
                }
            },
            cancelled: &|| host.sent.lock().unwrap().len() >= 20,
            control: &control,
        },
    );
    assert_eq!(*host.monitor_resets.lock().unwrap(), [441, 0]);
}

#[test]
fn stopping_live_waits_for_the_take() {
    let mut s = session();
    s.handle(Event::StartLive);
    assert!(s.handle(Event::StartLive).is_none());
    assert!(matches!(s.handle(Event::Stop), Some(Effect::Stop)));
    assert!(s.is_live());
    let effect = s.handle(Event::SetMonitor(Monitor::Output));
    assert!(matches!(
        effect,
        Some(Effect::Control(LiveControl::Monitor(Monitor::Output)))
    ));
}

fn list_cables(s: &mut Session, status: Cables) -> Option<Effect> {
    let generation = s.begin_cable_query();
    s.handle(Event::Cables(generation, Ok(status)))
}

#[test]
fn older_queries_cannot_clear_a_failed_switch_or_replace_newer_status() {
    let mut s = session();
    let old = s.begin_cable_query();
    list_cables(&mut s, cables(false, true));
    s.handle(Event::Cables(old, Ok(cables(false, false))));
    assert!(s.cables().speaker.is_some());
    s.handle(Event::SwitchCable(Cable::Speaker, false));
    let during = s.begin_cable_query();
    s.handle(Event::CablesSwitched(Err(Error::Io("refused".into()))));
    s.handle(Event::Cables(during, Ok(cables(false, false))));
    assert_eq!(s.cable_error(), Some("refused"));
    assert!(s.cables().speaker.is_some());
}

#[test]
fn cables_are_switched_one_at_a_time_and_kept_while_live() {
    let mut s = session();
    // Until the sound server answers there is nothing to switch.
    assert!(!s.can_switch(Cable::Microphone));
    list_cables(&mut s, cables(false, false));
    assert!(matches!(
        s.handle(Event::SwitchCable(Cable::Microphone, true)),
        Some(Effect::SwitchCable(Cable::Microphone, true))
    ));
    assert!(s.handle(Event::SwitchCable(Cable::Speaker, true)).is_none());
    assert!(!s.can_start_live());
    assert!(s.handle(Event::StartLive).is_none());
    list_cables(&mut s, cables(false, false));
    assert!(!s.can_start_live());
    s.handle(Event::CablesSwitched(Err(Error::Io("refused".into()))));
    assert_eq!(s.cable_error(), Some("refused"));
    assert!(s.can_switch(Cable::Microphone));

    list_cables(&mut s, cables(true, false));
    assert!(!s.is_connected(Cable::Microphone));
    s.handle(Event::ConnectCable(Cable::Microphone, true));
    assert!(s.is_connected(Cable::Microphone));
    s.handle(Event::StartLive);
    assert!(!s.can_switch(Cable::Microphone));
    assert!(s.can_switch(Cable::Speaker));
}

#[test]
fn the_virtual_speaker_replaces_the_microphone_and_is_heard() {
    let mut s = session();
    s.handle(Event::SetInput(device("usb")));
    s.handle(Event::ConnectCable(Cable::Speaker, true));
    assert_eq!(s.input(), &device("usb"));

    list_cables(&mut s, cables(false, true));
    s.handle(Event::ConnectCable(Cable::Speaker, true));
    assert_eq!(s.input(), &device("speaker"));
    assert_eq!(s.monitor(), Monitor::Output);

    // Without the cable the microphone returns, and nothing plays next to it.
    list_cables(&mut s, cables(false, false));
    assert_eq!(s.input(), &device("usb"));
    assert_eq!(s.monitor(), Monitor::Off);
}

#[test]
fn a_live_run_feeds_the_virtual_microphone_as_soon_as_it_exists() {
    let mut s = session();
    let effect = s.handle(Event::StartLive).unwrap();
    assert!(list_cables(&mut s, cables(true, false)).is_none());
    let Some(Effect::Control(created)) = s.handle(Event::ConnectCable(Cable::Microphone, true))
    else {
        panic!("the running job was not told")
    };
    let Some(Effect::Control(disconnected)) =
        s.handle(Event::ConnectCable(Cable::Microphone, false))
    else {
        panic!("the running job was not told")
    };

    let host = Arc::new(Fake::default());
    let ports = Ports {
        host: host.clone(),
        ..ports()
    };
    let (sender, control) = mpsc::channel();
    let mut controls = vec![disconnected, created];
    run(
        effect,
        &ports,
        Job {
            emit: &mut |_| {
                if let Some(control) = controls.pop() {
                    sender.send(control).unwrap();
                }
            },
            cancelled: &|| host.sent.lock().unwrap().len() >= 20,
            control: &control,
        },
    );
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.first(), Some(&None));
    assert!(sent.contains(&Some((device("feed"), 441))));
    assert_eq!(sent.last(), Some(&None));
}

#[test]
fn losing_the_live_speaker_ends_the_job_coherently() {
    let mut s = session();
    list_cables(&mut s, cables(false, true));
    s.handle(Event::ConnectCable(Cable::Speaker, true));
    s.handle(Event::StartLive).unwrap();
    assert!(matches!(
        list_cables(&mut s, cables(false, false)),
        Some(Effect::Stop)
    ));
    assert_eq!(s.monitor(), Monitor::Off);
}

struct FailingPlayback;

impl LiveHost for FailingPlayback {
    fn devices(&self) -> Result<Devices, Error> {
        Ok(Devices::default())
    }
    fn capture(&self, _: &Device, _: &Device, on_block: OnBlock<'_>) -> Result<(), Error> {
        let mut play = Playback::default();
        let _ = on_block(&[0.4; 960], &mut play, false)?;
        Err(Error::Io("Playback stopped".into()))
    }
}

#[test]
fn playback_failure_keeps_the_take() {
    let mut s = session();
    let effect = s.handle(Event::StartLive).unwrap();
    let id = effect.job().unwrap();
    let (_sender, control) = mpsc::channel();
    let ports = Ports {
        host: Arc::new(FailingPlayback),
        ..ports()
    };
    run(
        effect,
        &ports,
        Job {
            emit: &mut |event| {
                s.handle(Event::Job(id, event));
            },
            cancelled: &|| false,
            control: &control,
        },
    );
    assert!(!s.is_live());
    assert!(s.can_save());
    assert_eq!(s.source().unwrap().audio.frames(), 960);
    assert_eq!(s.result().unwrap().audio.frames(), 960);
    assert!(s.notice().unwrap().contains("Playback stopped"));
}
