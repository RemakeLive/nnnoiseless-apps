# denoise-tray

## Windows x64

WASAPI support through CPAL. Windows cannot create a virtual microphone without an audio driver, so the first-time setup is: install the app, then install [VB-Cable](https://vb-audio.com/Cable/) once. The app and `Install.cmd` do not bundle or silently install that driver. Steam Streaming Microphone and Speakers still work if they are already present.

### Install and use

1. Unpack `denoise-tray-v*-windows-x86_64.zip` and double-click `Install.cmd`. The script copies the app to `%LOCALAPPDATA%\denoise-tray`, adds a Start Menu shortcut, and opens the VB-Cable download page when no virtual cable is installed.
2. On the VB-Cable page download the Windows driver pack, extract it, run `VBCABLE_Setup_x64.exe` as administrator, and reboot if Setup asks.
3. Start **Denoised Microphone**. The first microphone row is enabled. Press **Start**. If Windows made CABLE Input or CABLE Output the default device, the app still uses a physical microphone and speakers.
4. In Discord, Meet, Zoom or another call app, select the virtual microphone shown on **Devices** (usually **CABLE Output**). Leave the physical devices as the Windows defaults.

**Install audio cable** on the Devices tab opens the same VB-Cable page. After the driver appears, press **Refresh devices**.

One VB-Cable is enough for outgoing denoised speech. Incoming call audio needs a second cable: VB-Cable A+B or Steam Streaming Speakers. Enable the output row, choose headphones under **Monitor on**, restart processing, and select that second playback device in the call app. **Off** processes the audio silently.

**Cancel PC echo** captures the selected playback device as a WASAPI loopback reference. If loopback cannot open, the microphone continues without cancellation.

The app supports one fixed cable per direction. Stop and start processing to apply routing changes. Cable endpoints stay hidden from the physical device lists. Settings and WASAPI endpoint IDs are stored in `%APPDATA%\denoise-tray.conf`. If an enabled route cannot open or a device disconnects, processing stops. Disable the affected row or reconnect the device and start again.

### Build and package

Build from the repository root with stable Rust (x64 MSVC), Visual Studio C++ Build Tools, Windows SDK, Git and CMake 3.28 or newer.

```powershell
cargo test --locked --manifest-path app/Cargo.toml
cargo build --release --locked --manifest-path app/Cargo.toml
powershell -File app\package-windows.ps1
.\app\target\release\denoise-tray.exe
```

The offline WAV command works without a virtual cable. The live `--test` command requires Linux and PipeWire.

## Linux with PipeWire

Linux noise suppression for calls on a PipeWire desktop. Choose a microphone and model on **General**, then press **Start**. The button and tray icon turn green while running. The first microphone is enabled on first launch. Switch from English to Spanish in **Settings**.

**Devices** manages up to six virtual devices. Names become PipeWire node descriptions. Multiple virtual microphones broadcast the same denoised input. Each virtual output processes call audio independently. Device edits take effect on the next start. **Refresh devices** rescans PipeWire in the background and preserves saved selections, including disconnected hardware.

**Cancel PC echo** is off by default. When enabled, the app captures the selected playback sink monitor as a read-only reference and cancels that audio from the microphone before denoising. It does not create a playback sink or play the reference. **Reference** defaults to the system output. If the monitor cannot be opened, the microphone continues without cancellation. Changes apply on the next start.

**Output gain** adjusts all virtual microphones and monitors while running, from −6 to +6 dB in 0.1 dB steps. **Reset gain** returns to 0 dB. Changes ramp over 5 ms. A separate peak limiter per stream adds 1 ms of lookahead. Below the limiting threshold +6 dB multiplies amplitude by about 2 and −6 dB halves it. The control acts after denoising and leaves hardware input volume unchanged.

**Output peak** shows the loudest post-gain microphone sample since the previous 50 ms refresh, or the loudest virtual output when capture is off. The scale runs from −60 to 0 dBFS and decays between peaks. **Limiting peaks** means at least one stream needed attenuation to stay within full scale. Lower the gain if it lights often. **Overload** indicates the inference queue dropped audio. Select a lighter model such as RNNoise or disable unused outputs.

Settings are saved to `$XDG_CONFIG_HOME/denoise-tray.conf` (or `~/.config/denoise-tray.conf`). Closing the window hides it if a tray host is available. The tray menu can show the window, toggle Start/Stop or quit.

Language and theme changes take effect immediately. The input and monitor menus list PipeWire sources and sinks at launch. Labels use the node description, nickname or name, with numbers for duplicates. **Mostrar todos los dispositivos/Show all devices** includes nodes marked virtual. Sink monitor sources (`*.monitor`) stay hidden from the microphone list unless that option is on, and then they are labeled as monitors. Saved selections stay visible and the app excludes its own virtual devices. The config stores PipeWire `node.name` values. Reselect any old ALSA entries marked unavailable.

- For outgoing speech, enable a microphone row, choose the physical input on General, and select the virtual microphone by name in the call application.
- For incoming speech, enable an output row and select that virtual output in the call application. **Monitor on** offers **Off** (process without playback), **System default** (let PipeWire choose the playback device), or a specific device. The config stores these as an empty value, `@default`, or the device name. Avoid routing the monitor back into the virtual sink.

A green square means the microphone is processing audio or the monitor has rendered queued audio in the last 250 ms. An output stays gray with monitoring off or while playback is waiting for audio. With only outputs enabled, the input selector is disabled and the level meter follows denoised output audio. If the microphone fails to open, the app warns you once and keeps enabled outputs running. Losing an explicitly selected microphone during streaming stops audio with an error. A monitor failure disables only that monitor and displays a warning.

The shared microphone pipeline and each output run the selected model on separate worker threads with bounded queues. PipeWire callbacks never wait for inference. Incoming audio goes only to the selected playback device. Headphones help prevent acoustic feedback. Both virtual devices use mono 48 kHz float audio. Live streams request 480 frames of mono float audio at 48 kHz. PipeWire handles hardware conversion. If the negotiated stream rate differs, the worker resamples to or from 48 kHz. Monitor playback buffers a quantum plus the larger of one quantum or 512 frames at 48 kHz, scaled to the playback rate. The virtual microphone primes with two quanta plus 512 frames. Playback uses short fades when recovering from starvation or dropping queued samples. Its queue limit follows the playback quantum. Live queues drop old samples on overflow. Independent hardware clocks can drift. PipeWire chooses the actual quantum.

## Build and run

Use stable Rust, CMake, a C++ compiler, pkg-config, libclang, PipeWire development headers, and FLTK's X11 dependencies (X11, Xext, Xft, Xinerama, Xcursor, Xrender, Xfixes, Pango and OpenGL). The tray uses KSNI. Run from the repository root.

```sh
cargo build --manifest-path app/Cargo.toml --locked --release
cargo test --manifest-path app/Cargo.toml --locked --release
app/target/release/denoise-tray
```

If a local PipeWire installation looks for configuration under /usr/local and the distribution files live under /usr/share, set `PIPEWIRE_CONFIG_DIR=/usr/share/pipewire`.

All five models run inference in Rust. RNNoise uses the built-in weights. The binary embeds the four student exports and loads them directly from memory. The engine validates their graph signatures and tensor shapes, and the app additionally verifies the published SHA-256 for i10. No external inference runtime or model files are needed.

## Exercise both directions without audio hardware

Run with a PipeWire server in your desktop session. Stop any other instance first. The generator needs Python 3 and eSpeak NG. The model argument defaults to rnnoise.

```sh
python3 app/make-test.py /tmp/speech.wav
bin=app/target/release/denoise-tray
for model in rnnoise tiny base small i10; do
    "$bin" --test /tmp/speech.wav "/tmp/mic-$model.wav" "$model" || exit 1
    "$bin" --offline /tmp/speech.wav "/tmp/file-$model.wav" "$model" || exit 1
    cmp "/tmp/mic-$model.wav" "/tmp/file-$model.wav" || exit 1
done
```

A second native PipeWire client records the virtual microphone and plays a reversed copy of the resampled input into the virtual sink. The test waits for all four mono ports in the PipeWire registry and links them by port ID. It requests a 2,048-frame quantum and schedules both denoisers on independent workers. Live mode still requests 480 frames. The graph clock paces the microphone. After all four streams enter Streaming, the test repeats a low-level pilot sample until the recorder and virtual sink have both received it. Only then does it send a 12-sample prefix on each leg to mark the start of the payload. The test checks the received call samples, drains the independent denoiser, and compares the 48 kHz monitor queue against offline inference sample for sample. It fails on missing links, timeout, microphone starvation or mismatched call audio. Use a 48 kHz graph. Both CLI modes bypass the live gain and limiter for this exact comparison. The Rust tests exercise live gain, overload, clipping protection and discontinuity recovery. Run the test without a session manager: wireplumber's autoconnect policy can attach extra links to the test nodes even with `node.autoconnect=false`, which intermittently corrupts the bit-exact comparison.

In live mode, the session manager handles system defaults. For an explicit microphone or monitor selection, the worker links its mono DSP port directly to each compatible audio port on the selected source or sink as the ports appear. It skips existing port pairs. Explicit capture averages the channels summed into the mono port. System-default capture keeps PipeWire’s mix. A direct route back through a denoise-tray virtual device triggers an error to prevent feedback. The selected device must publish usable audio ports.

Set `DENOISE_TRAY_TRACE=1` to log core synchronization, stream state changes, node IDs, direct links and live loop startup and shutdown to stderr. Each monitor also logs its slot, frames sent and rendered (excluding silence padding), overflow events, dropped frames and priming transitions. Counters restart on format negotiation.

The WAV contains the microphone recording as 16-bit mono PCM at 48 kHz. Reported latency runs from the first microphone submission to reception of its prefix. It excludes hardware latency. The test reads the monitor queue in place of a physical playback callback. While running, inspect the nodes with `pw-cli ls Node` and the links with `pw-link -l`.

## Float verification

The optional reference check needs FFmpeg and a Python environment with NumPy and onnxruntime. Only this development script uses ONNX Runtime.

```sh
python3 app/make-test.py /tmp/speech.wav
cargo build --manifest-path app/Cargo.toml --locked --release --example student_pcm
(cd app && python3 verify-students.py /tmp/speech.wav)
```

FFmpeg resampled 249,944 frames of 22,050 Hz speech plus seeded noise to 544,096 mono float32 samples at 48 kHz. Both engines received the same bytes. The reference ran ONNX Runtime 1.32.0 on CPU with zero initial caches, carrying state across hops and padding the tail. Results compare all aligned samples before clipping or PCM quantization. The tolerance is a maximum absolute error below 1e-5.

| Model | Hop | Delay in samples | Max absolute error | Bit-identical samples |
|---|---:|---:|---:|---:|
| tiny | 512 | 512 | 9.33930278e-6 | 7,219 |
| base | 512 | 512 | 3.75974923e-6 | 7,157 |
| small | 512 | 512 | 3.12179327e-6 | 7,070 |
| i10 | 320 | 704 | 4.24683094e-7 | 31,025 |

On this x86-64 build all four comparisons passed. Floating-point results can vary with CPU kernels. RNNoise has no corresponding student export. All five offline runs produced 544,096 frames. The release app tests exercised playback framing, split markers, damaged audio detection and monitor queue equality across all models in memory.

All five models also passed the native duplex test on a 48 kHz PipeWire graph with a 2,048-frame quantum. Each microphone WAV matched its offline WAV byte for byte, and all 544,096 monitor samples matched offline inference. This test covers the virtual devices and monitor queue. Desktop device selection and physical playback remain unverified.
