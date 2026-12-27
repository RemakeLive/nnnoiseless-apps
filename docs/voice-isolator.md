# Native RNNoise students vs. Inworld Voice Isolator

[Documentation index](README.md)

Keep the existing presets. The selected native student (`candidate-vi512.rnn`) scored 9.09 dB mean SI-SDR on 72 external mixtures, compared with 9.30 dB for `best`, 16.82 dB for Inworld offline, and 15.81 dB for Inworld streaming. It reduced residual on all six noise-only clips versus `best`, but it did not demonstrate a general benefit from distillation. A matched-width student and control scored almost identically in validation.

These are native i8 RNNoise students. They do not load the Inworld teacher at inference and are not the separate FastEnhancer ONNX/PyTorch weights. The external test compares different systems and latency budgets; it is not a speed comparison on the same hardware.

## External test results

The [frozen selection and hashes](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/frozen.json) preceded creation of the external pairs. The evaluation kept the validation-selected variant and processed every clip once per system, without post-test adjustments. The 85 five-second clips include 72 mixtures (40 speakers and 78 distinct utterances across the suite, with 117 distinct noise recordings), six clean-speech controls, six noise controls, and digital silence. Only 39 mixtures had measurable pause windows.

Values are case means in dB (speech metrics) or dBFS (residuals). Read [the external score table](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/final.csv) and [the summary with uncertainty intervals](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/summary.json) for medians, conditions, and outliers.

| System | Mixture SI-SDR | Mixture SNR | Pause residual | Clean SNR | Noise-only residual |
|---|---:|---:|---:|---:|---:|
| Built-in | 9.13 | 9.83 | −64.42 | 15.49 | −55.33 |
| Fast | 9.09 | 9.90 | −65.30 | 15.41 | −53.25 |
| Balanced | 9.33 | 10.08 | −64.43 | 15.47 | −54.39 |
| Best | 9.30 | 10.15 | −66.83 | 15.33 | −51.21 |
| Control 256 | 9.12 | 10.16 | −67.33 | 15.27 | −56.10 |
| VI 256 | 9.09 | 10.16 | −67.40 | 15.27 | −56.07 |
| VI 384 | 9.07 | 10.16 | −67.45 | 15.24 | −56.14 |
| VI 512 | 9.09 | 10.16 | −67.39 | 15.25 | −56.07 |
| Inworld offline | 16.82 | 16.94 | −90.45 | 48.05 | −47.20 |
| Inworld streaming | 15.81 | 15.98 | −80.89 | 37.90 | −63.65 |

- **Fidelity vs. Best:** VI 512 won 42 of 72 SI-SDR comparisons, but mean paired SI-SDR was −0.212 dB (95% interval −0.746 to +0.068). Mean SNR was +0.005 dB (−0.066 to +0.070). Its worst outlier was quiet speech with helicopter noise and a pause at −5 dB SNR: SI-SDR fell from −12.63 to −28.97 dB. The outlier was kept.
- **Fidelity vs. Inworld:** VI 512 was lower by 7.733 dB SI-SDR vs. offline (−9.159 to −6.550) and 6.724 dB vs. streaming (−8.158 to −5.465). It won two and six mixtures, respectively, but no full condition subgroup.
- **Residuals:** VI 512 averaged 4.86 dB less noise-only residual than `best` (6/6 cases) and 0.57 dB less during pauses (24/39 cases). It left more residual than either Inworld mode during pauses. None of the systems emitted nonzero PCM on the silence control.

### Protocol and limits

All models receive the same mono, signed 16-bit little-endian PCM at 48 kHz. Compare centered SI-SDR, direct SNR, and RMS pause residual on complete 100 ms windows with a digitally silent reference. No lag correction, edge trim, output-normalization, or clean-reference filtering is applied (except that SI-SDR inherently projects onto a scaled reference). Unavailable metrics are recorded as `null`. The numerical silence floor is approximately −210.31 dBFS, not an acoustic measurement. Lag is checked separately by cross-correlation within ±4,800 samples.

The Rust CLI compensates its 480-sample startup latency and flushes the output with default lookahead disabled. Inworld offline can use future context with 8 s windows and 2 s overlap. The streaming reference uses its real-time checkpoint with two frames of lookahead and a reported algorithmic delay of 3,008 samples (approximately 62.67 ms). The reference Inworld render uses CUDA fp32; score tables use its output rounded to PCM16 like the Rust CLI. File throughput does not predict callback latency. The [individual records](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/final-vi.jsonl) also retain floating-point measurements.

[LibriSpeech test-clean](https://www.openslr.org/12/) provides CC BY 4.0 speech. Only the CC BY [ESC-10 subset of ESC-50](https://github.com/karolpiczak/ESC-50/tree/33c8ce9eb2cf0b1c2f8bcf322eb349b6be34dbb6) is used for noise; its [per-file credits](https://github.com/karolpiczak/ESC-50/blob/33c8ce9eb2cf0b1c2f8bcf322eb349b6be34dbb6/LICENSE) identify the sources. The [case generator](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/vi_external.py) selects up to two first-five-second excerpts per speaker, resamples the sources to 48 kHz, and records IDs and mix parameters. These corpora are external to the local fine-tune. Unknown overlap with third-party pretraining is not excluded. Intervals use 10,000 speaker-group bootstrap samples on the mixtures; they do not cover other domains. These metrics do not evaluate intelligibility, naturalness, or speaker identity.

## Training and validation

The native variants were initialized from the 160-wide model and expand only the suppression GRU to 256, 384, or 512. Added units initially have no outgoing connections. The local Xiph split is the same as in the [native training guide](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md#data-and-redistribution); it does not guarantee speaker or environment separation. In addition to 1,024 existing sequences, there are 1,536 newly generated training sequences (1,396 mixtures, 70 noise-only, 70 clean). The 14.22 hours are mixed audio, not unique source recordings.

The [Inworld teacher](https://huggingface.co/inworld/voice-isolator) publishes code and weights under Apache-2.0. The local code revision was `888c4d4c8a74d7edd8ae9973e21de989060d0b3e` with T4 optimizations, and the weight revision was `9b0285b3fe8403aa8e2f1dbb2165a80a4294c970`. The teacher's NOTICE also identifies private pretraining data. This does not establish rights to release native weights derived from the Xiph input ranges; see the [redistribution gate](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md#data-and-redistribution). Neither teacher weights nor corpus audio are distributed here.

- [Teacher targets](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/teacher.jsonl): offline fp16 inference on the first 128 new mixtures, independent of fp32 benchmarking. The teacher beat both 4 dB and nominal input SNR on 127 cases. For those examples, clean-energy frames use 65% reference and 35% teacher spectral loss. Voice activity and gain losses remain anchored to the synthetic reference.
- [Training](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/vi_train.py): 3,840 Adam updates at 0.00006; seed 1729; 96 batches of 64 sequences; 50-frame truncated gradients; i8 simulation. The 256-wide control uses the same initialization, data and optimization without the teacher.
- [Selection](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/vi_select.py): score the i8 steps 640, 1,280, 2,560, and 3,840 on 85 validation clips and try gain-head multipliers 1.1 and 1.2. The score averages mean mixture SI-SDR and SNR and penalizes worse clean-speech SNR and excess pause and noise residual. All four selected step 1,280 × 1.1. VI 512's score exceeded the control by 0.00125 dB. At equal width, distillation changed mean SI-SDR by −0.00049 dB and SNR by +0.00051 dB, insufficient to establish a practical benefit. See [validation results](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/validation.csv) and the four [sweeps](https://github.com/RemakeLive/nnnoiseless-training/tree/main/training/results/vi).

### What the architecture may be limiting

The [22-band oracle](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/vi_oracle.py) fits gains to the clean waveform over the entire clip, using triangular band interpolation, windowed overlap-add, and a 480-sample hop. It does not model the full nonlinear runtime: it omits gain smoothing, silence handling, and pitch filtering. In the 72 validation mixes, the best native preset scored 13.15 dB mean SNR. The oracle reached 14.50 dB with high-pass filtering and 18.05 dB without it. Inworld scored 20.56 dB offline and 19.64 dB streaming. The oracle's numerical gap to the SNR bound was under 0.0015 dB for its simplified operator. These results motivate better spectral resolution or phase handling; they are not a bound on every output of the full Rust DSP.

## Cost and compatibility

Single-core Linux release measurements used a Xeon Platinum 8259CL. The CLI figures below include setup and I/O on 120 seconds of audio. The frame measurements exclude that overhead and reflect the calls in the [frame benchmark](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/frames.jsonl). All 96,000 instrumented calls finished below 10 ms on this machine, not a real-time scheduling guarantee. See [full CPU results](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/cost.json) for the existing presets as well.

| Variant | Weight bytes | CLI ms / 10 ms frame | Frame-call p99 | Median peak RSS |
|---|---:|---:|---:|---:|
| Best | 160,211 | 0.0574 | 0.0775 ms | 4,608 KiB |
| Control 256 | 315,251 | 0.1014 | 0.1398 ms | 5,096 KiB |
| VI 256 | 315,251 | 0.1014 | 0.1438 ms | 5,092 KiB |
| VI 384 | 607,987 | 0.2002 | 0.2948 ms | 6,528 KiB |
| VI 512 | 999,027 | 0.3156 | 0.4519 ms | 8,576 KiB |

The synchronized Tesla T4 fp32 file benchmark (without file I/O or model load) took 3.293 s offline and 3.404 s streaming per 20 seconds of audio. The checkpoints have 64.0M and 58.2M parameters, respectively, versus 998,959 for VI 512. These are distinct deployment measurements, not a device-normalized speed comparison.

The [candidate parity report](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/vi/val-candidates.jsonl) compares 170,000 validation frames per model, with maximum absolute output error 0.00010914 (limit 0.001). The four candidates reconstructed their exact i8 bytes. The existing CLI presets are unchanged; pass a local candidate explicitly:

```bash
../nnnoiseless/target/release/nnnoiseless --model training/candidate-vi512.rnn noisy.wav enhanced.wav
../nnnoiseless/target/release/nnnoiseless --model training/candidate-control256.rnn noisy.wav control.wav
../nnnoiseless/target/release/nnnoiseless --preset best noisy.wav reference.wav
```

## Reproduce

Run from the `nnnoiseless-training` repo root, using the pinned crate discovered by `training.paths`. The original setup used Rust 1.100.0, NumPy 2.2.6, SciPy 1.15.3, soundfile 0.14.0, and PyTorch 2.9.1+cu128 for RNNoise and 2.11.0+cu130 for the Inworld reference. Use `PYTHON_RN` to point to your RNNoise Python environment. The original `check` mode was designed to reconstruct the four exact calibrated artifacts and regenerate the archived CSVs, not rerun the benchmark. Its source manifest predates the split; strict source verification on the current modular tree fails because source paths and eleven Python files changed. Use the original source snapshot for that historical check; the training repository documents a separate model-hash check for the modular tree.

```bash
export PYTHON_RN="$(command -v python3)"
export OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 PYTHONDONTWRITEBYTECODE=1
crate="$("$PYTHON_RN" -c 'from training.paths import nnnoiseless_crate_dir; print(nnnoiseless_crate_dir())')"
cargo build --locked --release --manifest-path "$crate/Cargo.toml" --bin nnnoiseless
cargo build --locked --release --manifest-path bridge/Cargo.toml
cargo test --locked --release --manifest-path "$crate/Cargo.toml"
"$PYTHON_RN" -m unittest discover -s training
# Historical strict replay only, in the original source snapshot:
# bash training/vi_reproduce.sh check
```

The historical [full reproduction script](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/vi_reproduce.sh) was designed to run in a temporary checkout with `full`, given the original input and cache hashes, separate environments, `VI_REPO`, and a populated local teacher weight cache. It also downloads the external test inputs. It requires the referenced CPU/GPU dependencies and does not promise byte-identical retraining on a different CUDA stack. Do not use the external test for another round of selection.
