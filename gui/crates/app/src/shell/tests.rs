use super::*;
use gui_core::{
    Audio, AudioStore, Cable, DenoiseStream, Denoiser, Device, Devices, LiveFrame, LiveHost, Model,
    ModelId, OnBlock, Param, Progress, Settings, Track,
};
use iced_test::Simulator;
use std::path::Path;

struct Fake;

const RNNOISE: ModelId = ModelId::BuiltIn("rnnoise");
const LARGE: ModelId = ModelId::BuiltIn("large");

fn unused<T>() -> Result<T, Error> {
    Err(Error::Invalid("not used by these tests".into()))
}

impl Denoiser for Fake {
    fn models(&self) -> Vec<Model> {
        let model = |id, name: &str, tunable| Model {
            id,
            name: name.into(),
            summary: "Best for noisy speech and room echo".into(),
            tunable,
            unavailable: None,
        };
        vec![
            model(RNNOISE, "RNNoise original", true),
            model(LARGE, "FastEnhancer large", false),
        ]
    }
    fn inspect(&self, _: &Path) -> Result<Model, Error> {
        unused()
    }
    fn denoise(&self, _: &Audio, _: &Settings, _: Progress<'_>) -> Result<Audio, Error> {
        unused()
    }
    fn open(&self, _: &Settings) -> Result<Box<dyn DenoiseStream>, Error> {
        unused()
    }
}

impl AudioStore for Fake {
    fn load(&self, _: &Path) -> Result<Audio, Error> {
        unused()
    }
    fn save(&self, _: &Path, _: &Audio) -> Result<(), Error> {
        unused()
    }
}

impl LiveHost for Fake {
    fn devices(&self) -> Result<Devices, Error> {
        Ok(Devices::default())
    }
    fn capture(&self, _: &Device, _: &Device, _: OnBlock<'_>) -> Result<(), Error> {
        unused()
    }
}

impl CableHost for Fake {
    fn cables(&self) -> Result<Cables, Error> {
        unused()
    }
    fn switch(&self, _: Cable, _: bool) -> Result<Cables, Error> {
        unused()
    }
}

fn cables(microphone: bool, speaker: bool) -> Cables {
    let device = |name: &str| Device {
        id: Some(name.into()),
        name: name.into(),
    };
    Cables {
        server: "PulseAudio (on PipeWire 1.6.11)".into(),
        microphone: microphone.then(|| device("NNNoiseless Microphone")),
        speaker: speaker.then(|| device("NNNoiseless Speaker")),
    }
}

fn shell() -> Shell {
    let ports = Ports {
        denoiser: Arc::new(Fake),
        store: Arc::new(Fake),
        host: Arc::new(Fake),
        cables: Arc::new(Fake),
    };
    Shell::boot(ports, None).0
}

fn track(gain_db: f32) -> Track {
    let wave = |i: usize| {
        let t = i as f32 / 48_000.0;
        (t * 1_400.0).sin() * (0.05 + 0.5 * (t * 5.0).sin().powi(6)) * (1.0 - t * 0.2)
    };
    let left: Vec<f32> = (0..144_000).map(wave).collect();
    let right = left.iter().map(|s| s * 0.6).collect();
    let audio = Audio::new(48_000, vec![left, right]).unwrap();
    Track::new(audio.with_gain_db(gain_db))
}

impl Shell {
    fn send(&mut self, event: Event) -> Option<Effect> {
        self.session.handle(event)
    }

    /// Starts a job and finishes it with the given event.
    fn complete(&mut self, start: Event, done: JobEvent) {
        let id = self.send(start).unwrap().job().unwrap();
        self.send(Event::Job(id, done));
    }
}

fn ui(shell: &Shell) -> Simulator<'_, Message> {
    Simulator::with_size(Default::default(), gui_tokens::size::WINDOW, shell.view())
}

fn click(shell: &Shell, text: &str) -> Vec<Message> {
    let mut ui = ui(shell);
    ui.click(text).unwrap_or_else(|e| panic!("{text}: {e}"));
    ui.into_messages().collect()
}

fn capture(shell: &Shell, name: &str) {
    let image = ui(shell).snapshot(&gui_widgets::theme()).unwrap();
    if let Some(directory) = std::env::var_os("GUI_SNAPSHOT_DIR") {
        assert!(image
            .matches_image(PathBuf::from(directory).join(name))
            .unwrap());
    }
}

#[test]
fn buttons_send_their_events_only_when_available() {
    let mut shell = shell();
    assert!(click(&shell, "DENOISE FILE").is_empty());
    assert!(matches!(
        click(&shell, "RESET")[..],
        [Message::Session(Event::ResetSettings)]
    ));
    shell.complete(
        Event::Load("voice.wav".into()),
        JobEvent::Loaded(track(0.0)),
    );
    assert!(matches!(
        click(&shell, "DENOISE FILE")[..],
        [Message::Session(Event::Denoise)]
    ));
    shell.send(Event::Denoise);
    assert!(matches!(
        click(&shell, "STOP")[..],
        [Message::Session(Event::Stop)]
    ));
}

#[test]
fn the_cable_dialog_covers_the_screen_and_switches_cables() {
    let mut shell = shell();
    let _ = shell.update(Message::ShowCables(true));
    let generation = shell.session.begin_cable_query();
    shell.send(Event::Cables(generation, Ok(cables(false, false))));

    // A click outside only closes the dialog, whatever is below.
    assert!(matches!(
        click(&shell, "RESET")[..],
        [Message::ShowCables(false)]
    ));

    // The first segment after the caption turns the virtual microphone on.
    let mut ui = ui(&shell);
    let caption = ui.find("CABLE").unwrap().bounds();
    ui.point_at((caption.x + caption.width + 25.0, caption.center_y()));
    let _ = ui.simulate(iced_test::simulator::click());
    assert!(matches!(
        ui.into_messages().collect::<Vec<_>>()[..],
        [Message::Session(Event::SwitchCable(
            Cable::Microphone,
            true
        ))]
    ));
}

// Set `GUI_SNAPSHOT_DIR` to an empty directory to write one PNG per state. They are
// separate tests so that they render in parallel.

#[test]
fn renders_empty() {
    capture(&shell(), "empty");
}

#[test]
fn renders_a_denoise_in_progress() {
    let mut shell = shell();
    let loaded = JobEvent::Loaded(track(0.0));
    shell.complete(Event::Load("voice.wav".into()), loaded);
    let id = shell.send(Event::Denoise).unwrap().job().unwrap();
    shell.send(Event::Job(id, JobEvent::Progress(0.6)));
    capture(&shell, "busy");
}

#[test]
fn renders_a_stale_result() {
    let mut shell = shell();
    let loaded = JobEvent::Loaded(track(0.0));
    shell.complete(Event::Load("voice.wav".into()), loaded);
    shell.complete(Event::Denoise, JobEvent::Denoised(track(-9.0)));
    shell.send(Event::SetParam(Param::MaxAttenuation, 0.4));
    shell.send(Event::SetParam(Param::VadThreshold, 0.3));
    shell.send(Event::SetEqBand(1, 0.25));
    shell.send(Event::SetEqBand(4, 0.8));
    shell.send(Event::SetLowCut(true));
    capture(&shell, "stale");
}

#[test]
fn renders_live() {
    let mut shell = shell();
    shell.send(Event::SetModel(LARGE));
    shell.send(Event::SetEqBand(3, 0.7));
    let microphone = Device {
        id: Some("usb".into()),
        name: "Scarlett 2i4 USB Input 1 Mic/Inst/Line".into(),
    };
    shell.send(Event::SetInput(microphone));
    let id = shell.send(Event::StartLive).unwrap().job().unwrap();
    for i in 0..300 {
        let t = i as f32 / 40.0;
        let speech = 0.35 * (t * 4.0).sin().max(0.0).powi(2);
        let frame = LiveFrame {
            input: (speech + 0.05, speech * 0.5 + 0.02),
            output: (speech, speech * 0.45),
            speech: None,
            latency_ms: 14.7,
            load: 0.12,
            dropped: false,
        };
        shell.send(Event::Job(id, JobEvent::Live(frame)));
    }
    capture(&shell, "live");
}

#[test]
fn renders_the_cable_dialog() {
    let mut shell = shell();
    let _ = shell.update(Message::ShowCables(true));
    let generation = shell.session.begin_cable_query();
    shell.send(Event::Cables(generation, Ok(cables(true, false))));
    capture(&shell, "cables");
}

#[test]
fn stale_cable_status_cannot_reverse_a_switch() {
    let mut shell = shell();
    let generation = shell.session.begin_cable_query();
    shell.send(Event::Cables(generation, Ok(cables(false, false))));
    let _ = shell.update(Message::ShowCables(true));
    let before = shell.session.begin_cable_query();
    shell.send(Event::SwitchCable(Cable::Microphone, true));
    let during = shell.session.begin_cable_query();
    assert!(!shell.session.can_start_live());
    let _ = shell.update(Message::CablesSwitched(Ok(cables(true, false))));
    assert!(shell.session.can_start_live());
    for generation in [before, during] {
        let _ = shell.update(Message::Session(Event::Cables(
            generation,
            Ok(cables(false, false)),
        )));
        assert!(shell.session.cables().microphone.is_some());
    }
}

#[test]
fn renders_a_low_rate_equalizer_with_independent_band_controls() {
    for rate in [8_000, 16_000] {
        let mut shell = shell();
        let audio = Audio::new(rate, vec![vec![0.25; 800]]).unwrap();
        shell.complete(
            Event::Load("voice.wav".into()),
            JobEvent::Loaded(Track::new(audio)),
        );
        for size in [gui_tokens::size::WINDOW, (1240.0, 780.0)] {
            let mut simulator = Simulator::with_size(Default::default(), size, shell.view());
            let left = simulator.find("1  INPUT EQUALIZER").unwrap().bounds().x;
            let right = simulator.find("2  AI MODEL").unwrap().bounds().x;
            let bottom = simulator.find("3  NOISE REDUCTION").unwrap().bounds().y;
            let mut previous = left;
            for (_, label) in gui_core::EQ_BANDS {
                let target = simulator.find(label).unwrap();
                let bounds = target.bounds();
                assert!(bounds.x >= previous, "{label}: {bounds:?}");
                assert!(bounds.x + bounds.width < right, "{label}: {bounds:?}");
                assert!(bounds.y + bounds.height < bottom, "{label}: {bounds:?}");
                let visible = target.visible_bounds().unwrap();
                assert!((visible.width - bounds.width).abs() < 0.1);
                assert!((visible.height - bounds.height).abs() < 0.1);
                previous = bounds.x + bounds.width;
                // Each compact dial lies above its value pill and caption. Scroll
                // its center to verify the real widget emits the correct band.
                simulator.point_at((bounds.center_x(), bounds.y - 55.0));
                simulator.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                    delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
                })]);
            }
            let messages = simulator.into_messages().collect::<Vec<_>>();
            assert_eq!(messages.len(), gui_core::EQ_BANDS.len());
            for (i, message) in messages.iter().enumerate() {
                assert!(
                    matches!(
                        message,
                        Message::Session(Event::SetEqBand(band, value)) if *band == i && *value > 0.5
                    ),
                    "band {i}"
                );
            }
        }
        if rate == 8_000 {
            capture(&shell, "low-rate-eq");
        }
    }
}
