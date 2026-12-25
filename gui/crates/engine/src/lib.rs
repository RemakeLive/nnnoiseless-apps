//! Adapters that connect `gui-core` to `nnnoiseless`, WAV files and the sound card.

#[cfg_attr(not(target_os = "linux"), path = "no_cables.rs")]
mod cables;
mod cpal_host;
mod models;
mod rnnoise;
mod stream;
mod wav;

pub use cables::PulseCables;
pub use cpal_host::CpalHost;
pub use models::{find_onnx_runtime, Models};
pub use wav::WavStore;

/// Creates the PulseAudio authentication cookie when none exists.
///
/// The protocol's authentication field is fixed at 256 bytes, and servers
/// reject any other length even when they do not authenticate by cookie.
/// pipewire-pulse never writes one, so the first connection fails on most
/// PipeWire systems unless a client does it. The contents are not validated
/// there; a real PulseAudio server always ships its own, which then takes
/// precedence because the file already exists.
#[cfg(target_os = "linux")]
pub(crate) fn ensure_cookie() {
    use std::{io::Read, os::unix::fs::PermissionsExt, path::PathBuf};

    if pulseaudio::cookie_path_from_env().is_some() {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let dir = home.join(".config/pulse");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut cookie = [0u8; 256];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let _ = random.read_exact(&mut cookie);
    }
    let path = dir.join("cookie");
    if std::fs::write(&path, cookie).is_err() {
        return;
    }
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
}
