# Noiseless for Serein

## Install the control plugin

In Serein open **Settings → Extensions → Import** and select
`noiseless.serein-extension`. Review the local package, allow
`audio_settings` and enable it. Open **Noiseless · Supresión de ruido**,
choose **Usar RNNoise** or **Desactivar supresión**, and review the proposed
change before applying it. This modifies Serein's custom audio profile.
Disabling the plugin does not undo an applied setting.

The WebAssembly package controls Serein's built-in RNNoise. It cannot
access voice samples, open a microphone, load external models or bridge
audio to another process.

Build from this directory with the Rust Wasm target installed and a sibling
checkout of Serein at the SDK revision in Cargo.toml.

```sh
cargo test --locked
cargo build --locked --release --target wasm32-unknown-unknown
mkdir -p ../dist
python3 ../../Serein/extensions/pack.py manifest.json \
  target/wasm32-unknown-unknown/release/noiseless.wasm \
  ../dist/noiseless.serein-extension --license ../app/LICENSE
```

## Native filter for a custom host build

[native.rs](native.rs) implements the proposed Rust `VoiceEndpoint` API.
Compile this module in the host alongside `discord-voice` and add a dependency
on [nnnoiseless-pcm](../app/pcm). This requires a build of Serein with
`Audio::start_with_endpoint`. It is independent of the installable plugin.

After explicit opt-in, load the filter before starting the worker, disable
built-in suppression to avoid filtering twice, and use the call's existing
devices, channels and event callback.

```rust,ignore
use discord_voice::audio::{Audio, Input};
let filter = native::Noiseless(nnnoiseless_pcm::VoiceFilter::new("tiny")?);
let audio = Audio::start_with_endpoint(
    devices, capture, playback, emit, Input::Microphone, Box::new(filter),
);
```

Each call owns its filter. It handles 48 kHz mono f32 frames, adds 1024
samples of delay, and drops failed blocks. No samples are exported. For a
player producing its own PCM, use a separate endpoint with `Input::Generated`
and a bounded queue. A player running in another process needs an explicit
transport and permission model. No system-wide device or driver is installed.
