# Desktop GUI

Real-time microphone denoising and WAV processing with every model in this
repository. The design system and architecture are in [DESIGN.md](DESIGN.md).

## Run

```sh
cd gui
cargo run --release                # or: cargo run --release -- input.wav
```

On Linux, building needs the ALSA headers (`libasound2-dev` on Debian,
`alsa-lib` on Arch). Audio goes through PulseAudio or PipeWire when available.

## Use

- **LIVE** processes the microphone until **STOP**. Input and output scroll
  together, and the dimmed shape behind the output is what was removed. The run
  is then kept as a take (its first five minutes) that you can save or process again.
- **LISTEN** plays the input or output while live. Use headphones: speakers next
  to a microphone feed back.
- **OPEN**, **DENOISE FILE** and **SAVE** process a WAV file. Results are 48 kHz, 16 bit.
  Input supports 8–384 kHz packed 8/16/24/32-bit integer PCM and 32-bit float.
  Export padded PCM (including 24 valid bits in a 32-bit container) as packed
  PCM first. Decoded and resampled audio must each fit in 256 MiB across all
  channels, measured as 32-bit samples.
- The **equalizer** shapes the signal before the model hears it.
- Drag knobs vertically, or scroll. Double click restores the initial value.

Every setting applies immediately while live. For a file, denoise it again.
Choose the microphone and playback device before going live.

## Virtual cables (Linux)

**CABLES** connects the app with other programs, on PipeWire and on PulseAudio.
No extra tools are needed.

| Cable | In the other program | In this app |
| --- | --- | --- |
| Virtual microphone | Choose "NNNoiseless Microphone" as its microphone | **SEND OUTPUT** delivers the clean signal |
| Virtual speaker | Choose "NNNoiseless Speaker" as its speaker | **USE AS INPUT** cleans what it plays |

Turn the cable on, connect it, and press **LIVE**. The virtual microphone is silent
while the app is not live. The app has one input at a time: your microphone or the
virtual speaker.

Cables stay after closing the app, so other programs keep their device. They end when
you turn them off or log out. If you make a virtual cable the system default, choose
a real device in **INPUT FROM** and **LISTEN ON**.

## Models

| Models | Needs |
| --- | --- |
| FastEnhancer large, RNNoise original | Nothing: they are part of the program |
| RNNoise fast, balanced, best | `variant-small.rnn`, `candidate-balanced.rnn`, `variant-large.rnn` |
| FastEnhancer nano, base, mini, rb50, rc05 | `<name>.onnx` and ONNX Runtime 1.24 or later |
| Your own RNNoise model | **ADD .RNN** |

Model files are looked up in `$NNNOISELESS_MODELS`, in `models/` next to the
program, and in this checkout. ONNX Runtime is taken from `$ORT_DYLIB_PATH` (an
absolute path), from next to the program, or from the system library folder.

The three RNNoise presets are not bundled because their
[redistribution terms are under review](../docs/models.md#native-rnnoise).
FastEnhancer models have no adjustable parameters, so those controls are inactive.
When distributing the program, include the
[FastEnhancer license](../web/public/licenses/FastEnhancer-MIT.txt).

## Known limitations in the Linux audio backend

Three issues live in the `pulseaudio`/`cpal` dependencies and cannot be fixed
in this workspace without vendoring them:

- If the server kills a playback stream (for example when a cable's null sink
  is unloaded while monitoring), tearing the stream down can deadlock: the
  reactor ignores `PlaybackStreamKilled` and the deletion acknowledgement is
  never released. If the interface stops responding after a cable disappears
  underneath it, restart the application.
- Cable playback streams are ordinary movable streams. PulseAudio's stream
  rescue can move them to the default physical output if the cable sink
  vanishes, which would play microphone audio through the speakers. Remove
  cables from this application, not from external tools, while live.
- Each sound-device rescan opens a short-lived connection whose reactor
  thread can linger; the cost is a few threads and sockets per rescan.

Upstream patches are small and localized (handle the killed-stream events,
expose a `no_move` stream flag, wake idle reactors on shutdown); the
dependency set is a single crate.

## Develop

```sh
cargo test --workspace
cargo run -p gui-widgets --example gallery     # every component
cargo run -p gui-engine --example devices      # sound devices and models found
cargo run -p gui-engine --example cables       # virtual cables: status, on, off
GUI_SNAPSHOT_DIR=/tmp/shots cargo test -p nnnoiseless-gui   # one PNG per state
```
