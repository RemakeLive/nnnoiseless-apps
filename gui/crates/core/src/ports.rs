use crate::{Audio, EqSettings, Settings};
use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Sample rate of every live stream.
pub const STREAM_RATE: u32 = 48_000;

/// Receives progress in `0.0..=1.0`. [`ControlFlow::Break`] asks the job to stop.
pub type Progress<'a> = &'a mut dyn FnMut(f32) -> ControlFlow<()>;

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    Cancelled,
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Invalid(m) | Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

/// Identifies a model across the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelId {
    BuiltIn(&'static str),
    File(PathBuf),
}

/// What the user can choose from.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: ModelId,
    pub name: String,
    /// One short sentence on when to use it.
    pub summary: String,
    /// Whether it honors the gain, gate and pitch parameters.
    pub tunable: bool,
    /// Why it cannot run on this machine, if it cannot.
    pub unavailable: Option<String>,
}

impl std::fmt::Display for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        if self.unavailable.is_some() {
            f.write_str(" (unavailable)")?;
        }
        Ok(())
    }
}

/// A set of denoising models.
///
/// Audio is normalized. Input gain, equalizer and output gain are applied by the caller;
/// adapters read only the model and its own parameters from [`Settings`].
pub trait Denoiser: Send + Sync {
    /// The first model is the default.
    fn models(&self) -> Vec<Model>;

    /// Checks a user-supplied model file.
    fn inspect(&self, path: &Path) -> Result<Model, Error>;

    /// Processes a whole file. Returns [`Error::Cancelled`] if `progress` breaks.
    fn denoise(
        &self,
        audio: &Audio,
        settings: &Settings,
        progress: Progress<'_>,
    ) -> Result<Audio, Error>;

    /// Starts a mono stream at [`STREAM_RATE`].
    fn open(&self, settings: &Settings) -> Result<Box<dyn DenoiseStream>, Error>;
}

/// A running model.
///
/// Output is aligned: the n-th sample out corresponds to the n-th sample in. It arrives
/// late, and `finish` releases whatever is still held back.
pub trait DenoiseStream {
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<(), Error>;

    fn finish(&mut self, output: &mut Vec<f32>) -> Result<(), Error>;

    /// Applies new parameters. Returns `false` if the stream must be reopened instead.
    fn update(&mut self, settings: &Settings) -> bool;

    fn latency_samples(&self) -> usize;

    /// Probability that the last output was speech, if the model estimates it.
    fn speech(&self) -> Option<f32>;
}

/// Reads and writes audio files.
pub trait AudioStore: Send + Sync {
    fn load(&self, path: &Path) -> Result<Audio, Error>;
    fn save(&self, path: &Path, audio: &Audio) -> Result<(), Error>;
}

/// A sound card endpoint. Without an id it follows the system default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: Option<String>,
    pub name: String,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            id: None,
            name: "System default".into(),
        }
    }
}

impl std::fmt::Display for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// The endpoints a [`LiveHost`] found. The system default is not listed by hosts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Devices {
    pub inputs: Vec<Device>,
    pub outputs: Vec<Device>,
}

impl Devices {
    /// Puts the system default first.
    pub(crate) fn with_default(mut self) -> Self {
        self.inputs.insert(0, Device::default());
        self.outputs.insert(0, Device::default());
        self
    }
}

/// What to play after a block.
#[derive(Clone, Debug, Default)]
pub struct Playback {
    /// Discard previously buffered monitor audio before playing this block.
    pub reset_listen: bool,
    /// For the listening device. Empty when nobody listens.
    pub listen: Vec<f32>,
    /// For the endpoint in `cable_to`.
    pub cable: Vec<f32>,
    /// The virtual cable to feed, if one is connected.
    pub cable_to: Option<Device>,
}

/// Called with new microphone samples, possibly none, and whether capture or playback
/// lost audio since the last call. The buffers of the second argument arrive empty.
pub type OnBlock<'a> =
    &'a mut dyn FnMut(&[f32], &mut Playback, bool) -> Result<ControlFlow<()>, Error>;

/// Moves audio between the sound card and the application, in mono at [`STREAM_RATE`].
pub trait LiveHost: Send + Sync {
    fn devices(&self) -> Result<Devices, Error>;

    /// Captures until `on_block` breaks. It is called regularly even without new audio.
    /// After a break the host may deliver one final block of buffered input
    /// for the take, with playback ignored.
    /// Outputs are opened only once there is something to play on them.
    fn capture(&self, input: &Device, output: &Device, on_block: OnBlock<'_>) -> Result<(), Error>;
}

/// A virtual device that connects this application with others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cable {
    /// Other applications record the processed signal from it.
    Microphone,
    /// Other applications play into it, and that becomes the input.
    Speaker,
}

/// The virtual cables that exist, as the endpoints this application uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cables {
    /// The sound server, for display.
    pub server: String,
    /// Where to play what [`Cable::Microphone`] delivers.
    pub microphone: Option<Device>,
    /// Where to capture what was played into [`Cable::Speaker`].
    pub speaker: Option<Device>,
}

impl Cables {
    pub fn get(&self, cable: Cable) -> Option<&Device> {
        match cable {
            Cable::Microphone => self.microphone.as_ref(),
            Cable::Speaker => self.speaker.as_ref(),
        }
    }
}

/// Creates and removes virtual cables in the sound server.
pub trait CableHost: Send + Sync {
    fn cables(&self) -> Result<Cables, Error>;

    /// Creates or removes one cable. Does nothing if it is already so.
    fn switch(&self, cable: Cable, on: bool) -> Result<Cables, Error>;
}

/// The adapters an application runs with.
#[derive(Clone)]
pub struct Ports {
    pub denoiser: Arc<dyn Denoiser>,
    pub store: Arc<dyn AudioStore>,
    pub host: Arc<dyn LiveHost>,
    pub cables: Arc<dyn CableHost>,
}

/// Applies input gain and equalizer to a whole file.
pub(crate) fn prepare(audio: &Audio, gain_db: f32, eq: &EqSettings) -> Audio {
    let audio = audio.with_gain_db(gain_db);
    if !eq.enabled || eq.is_flat() {
        return audio;
    }
    audio.map_channels(|channel| {
        let mut channel = channel.to_vec();
        crate::Equalizer::new(eq, audio.rate()).process(&mut channel);
        channel
    })
}
