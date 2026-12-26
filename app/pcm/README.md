# nnnoiseless-pcm

A Rust audio filter for hosts that already own their audio streams.
Use a path dependency on this directory or a pinned Git revision of
`RemakeLive/nnnoiseless-apps` with package name `nnnoiseless-pcm`.
The crate embeds the same five models as denoise-tray and has no GUI,
sound server, driver, socket or camera dependency.

```rust
use nnnoiseless_pcm::VoiceFilter;

fn main() -> anyhow::Result<()> {
    let mut outgoing = VoiceFilter::new("tiny")?;
    let mut incoming = VoiceFilter::new("rnnoise")?;
    let mut mic = [0.0_f32; 480];
    let mut remote = [0.0_f32; 960];
    outgoing.process(&mut mic)?;    // before the host's voice encoder
    incoming.process(&mut remote)?; // after decoding, before playback
    outgoing.reset();               // discard queued speech on mute
    Ok(())
}
```

The host supplies normalized mono f32 at 48 kHz. Each call replaces its
buffer in place. The first 1024 samples (21.33 ms) are silent. Use one
instance per independent stream, created outside the audio callback.
Run inference on a processing worker with a bounded queue. Reset both the
queue and filter on discontinuity, mute, device change and reconnection.
Keep the host's mute, permission and push-to-talk checks in force. If a
filter fails, it silences the block. Use `Pipeline::push` with a final
flush for finite clips where the delayed tail must be preserved.

A host plugin needs access to decoded PCM and a way to replace the
samples before encoding or playback. A command or volume API alone cannot
do this. For an in-app source or sink, route the host's own decoded audio
through the same buffers. This does not register a system microphone,
open an IPC channel, or expose speech to other processes. A separate
application needs an agreed transport or a system endpoint.

Run `cargo test --locked --release -p nnnoiseless-pcm` from `app/`.
Redistributors should retain the notices listed in the root README.
