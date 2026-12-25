//! Application core: audio, settings, session state and the ports it needs.
//!
//! This crate has no dependencies. It never touches a GUI toolkit, a file, a sound
//! card or a denoising library; adapters implement the traits in [`ports`](Ports).

mod audio;
mod eq;
mod live;
mod ports;
mod ramp;
mod session;
mod settings;

pub use audio::{Audio, Overview, Track, OVERVIEW_COLUMNS};
pub use eq::{EqSettings, Equalizer, EQ_BANDS, EQ_LIMIT_DB};
pub use live::{LiveConfig, LiveControl, LiveFrame, Monitor, SECONDS_PER_COLUMN};
pub use ports::{
    AudioStore, Cable, CableHost, Cables, DenoiseStream, Denoiser, Device, Devices, Error,
    LiveHost, Model, ModelId, OnBlock, Playback, Ports, Progress, STREAM_RATE,
};
pub use session::{run, Busy, Effect, Event, Job, JobEvent, JobId, Scope, Session, Task};
pub use settings::{ChannelLink, Param, Settings, Spec};
