# Native RNNoise model results

[Documentation index](README.md)

The built-in model remains the default. Use `fast` when CPU cost matters, `balanced` as the general-purpose opt-in choice, and `best` for the highest mean fidelity measured on the internal suites. The names are trade-offs, not rankings for every recording. See [training and data provenance](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md) before redistributing derived weights.

## Presets and model formats

| CLI choice | Weight file | Suppression GRU width | Bytes | Matrix MACs / active frame |
|---|---|---:|---:|---:|
| No options | `nnnoiseless/src/weights.rnn` (v1) | 96 | 87,521 | 86,952 |
| `--preset fast` | `training/variant-small.rnn` (v2) | 48 | 49,219 | 48,744 |
| `--preset balanced` | `training/candidate-balanced.rnn` (v2) | 96 | 87,571 | 86,952 |
| `--preset best` | `training/variant-large.rnn` (v2) | 160 | 160,211 | 159,400 |
| `--model training/candidate.rnn` | Original T4 experiment (v2) | 96 | 87,571 | 86,952 |

The first three layer widths are 24/24/48. A 10 ms frame uses one MAC per matrix coefficient, excluding biases, gate operations, and DSP. The runtime widens i8 weights to f32 unless configured for the low-memory implementation. The CLI embeds the preset weights and rejects combining `--preset` and `--model`. The public library API is unchanged.

```bash
cargo build --release --locked --bin nnnoiseless
target/release/nnnoiseless --preset balanced noisy.wav enhanced.wav
```

## Resized models: quality and cost

The [validation suite](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/variants/validation.jsonl) and [test suite](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/variants/test.jsonl) each contain 72 mixtures, 6 clean-speech controls, 6 noise-only controls, and digital silence. Each mixture lasts 20 seconds and uses a grid of six SNRs (−5 to +20 dB), with or without foreground noise, with or without inserted pauses, and three nominal PCM levels. The [suite generator](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/suite.py) checks block separation among splits, but the mixtures reuse blocks and do not establish that speakers and recording environments are independent.

| Model | Validation SI-SDR / SNR, dB | Test SI-SDR / SNR, dB | Test SI-SDR wins vs. built-in | CLI wall time (120 s) | Median peak RSS |
|---|---:|---:|---:|---:|---:|
| Built-in | 12.011 / 12.421 | 12.409 / 12.824 | — | 0.53157 s | 4,352 KiB |
| T4 candidate | 11.824 / 12.223 | 12.297 / 12.651 | 25/72 | 0.52448 s | 4,352 KiB |
| Fast | 12.609 / 12.981 | 13.015 / 13.380 | 67/72 | 0.45241 s | 4,096 KiB |
| Balanced | 12.638 / 13.004 | 13.183 / 13.522 | 72/72 | 0.53241 s | 4,288 KiB |
| Best | 12.783 / 13.145 | 13.305 / 13.632 | 72/72 | 0.68704 s | 4,608 KiB |

These are means in dB across individual mixtures. Timing and memory are medians from [10 interleaved runs](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/variants/cost.json) per model after warm-up on a Xeon Platinum 8259CL, using one pinned logical CPU, Rust 1.100.0 in release mode, and identical 120-second input. Time includes the complete CLI, file I/O, and GNU time. Relative to the built-in model, `fast` reduced MACs by 43.94% and wall time by 14.89%. `best` was 29.25% slower, buying about +0.123 dB test SI-SDR over `balanced`; that margin has not been evaluated in a listening test.

The worst `fast` regression was a −5 dB input with pauses (case 4): SI-SDR fell from 4.040 to 2.227 dB, and pause residual rose from −45.91 to −36.57 dBFS. `balanced` won on 39 of 44 measurable test pauses but its worst residual rose by 19.107 dB (case 60). Noise-only residual was worse on validation and better on test than the built-in model, with just six cases per split. Do not infer a noise-only suppression guarantee. All five models returned exact zero for digital silence.

Metrics compare directly to aligned references: mean-centered SI-SDR, direct SNR, and residual RMS on complete 100 ms windows of digital silence in the reference. Positive fidelity deltas and negative residual deltas indicate improvements. Report distributions as well as means: the numerical floor for exact silence (−210.309 dBFS) can noticeably lower a mean. No blinded listening was conducted. See the [separate Inworld comparison](voice-isolator.md) for an external test where the relative ranking changed.

### Reproduce the resized-model results

The [frozen manifest](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/variants/frozen.json) records candidate hashes, final selection, and evaluation inputs. Weights were selected on validation before the single held-out pass. The frozen manifest left the large model without a preset; exposing it later as `best` did not change weights or evaluation. `fast` is the 48-wide checkpoint at step 1,280 with gain scale 1.30, and `best` is the 160-wide checkpoint at step 2,560 with gain scale 1.15. The width changes start from `balanced`: the 48-wide variant selects units using activation and gain-head norms and projects the removed units by regularized least squares; the 160-wide variant adds units with zero outgoing connections initially. The [training sweeps](https://github.com/RemakeLive/nnnoiseless-training/tree/main/training/results/variants) keep per-step validation, calibration, and parity evidence.

Run from the root in the environment described in the [training guide](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md). The first block rebuilds and validates the existing selected weights without retraining. Evaluation requires the original data and the final test should not be used to rescore candidate selection.

Run from the `nnnoiseless-training` repo root using the pinned crate:

```bash
export OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1
crate="$(python3 -c 'from training.paths import nnnoiseless_crate_dir; print(nnnoiseless_crate_dir())')"
awk '$2 != "src/weights.rnn"' training/results/inputs.sha256 | sha256sum -c -
grep '  src/weights.rnn$' training/results/inputs.sha256 | (cd "$crate" && sha256sum -c -)
cargo build --locked --release --manifest-path "$crate/Cargo.toml" --bin nnnoiseless
cargo build --locked --release --manifest-path bridge/Cargo.toml
cargo test --locked --all-targets --manifest-path "$crate/Cargo.toml"
python -m unittest discover -v -s training
out=$(mktemp -d)
models=(training/candidate-balanced.rnn training/candidate.rnn training/variant-small.rnn training/variant-large.rnn)
python training/suite.py val "$out/validation.jsonl" "${models[@]}"
python training/variant_cost.py "$out/cost.json" "${models[@]}"
python training/suite.py test "$out/test.jsonl"
```

To rerun training, first prepare the [feature cache](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md#prepare-the-original-cache). Use the same spectral cache as the balanced run; its [reference](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/balance.py) and [feature code](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/spectral.py) are tracked. Use fresh run names.

```bash
out=$(mktemp -d)
python training/variants.py repro48 48 --groups 96
python training/variants.py repro160 160 --groups 64 --lr 0.00008
dir=training/checkpoints/variants
python training/waveform.py "$out/sweep.jsonl" training/candidate-balanced.rnn "$dir"/{repro48,repro160}/step-*.rnn
python training/suite.py val "$out/selection.jsonl" training/candidate-balanced.rnn training/candidate.rnn \
  "$dir"/repro48/step-{3840,2560,1280}.rnn "$dir"/repro160/step-{2560,1920,1280,640}.rnn
python training/calibrate.py "$out/scale" "$out/calibration.jsonl" \
  "$dir"/repro48/step-{3840,2560,1280}.rnn "$dir"/repro160/step-{1920,2560}.rnn --scales 1.15 1.3
python training/suite.py val "$out/scaled-val.jsonl" training/candidate-balanced.rnn "$out"/scale/*.rnn
python training/train.py variants/repro-scratch --groups 1 --batch 8 --widths 9 7 11 16
python training/export.py "$dir/repro-scratch" "$out/scratch.rnn"
cmp "$dir/repro-scratch/best.rnn" "$out/scratch.rnn"
```

CUDA repeats of the resized runs had similar validation losses but differed by 841 and 10,651 bytes after calibration for widths 48 and 160, respectively. The repeats did not alter selection. [Frozen pre-calibration files](https://github.com/RemakeLive/nnnoiseless-training/tree/main/training/results/variants/precalibration) allow tests to reconstruct the exact final bytes without reproducing the GPU training. On each 85-case suite, the archived Rust/PyTorch parity check compared 170,000 frames × 23 outputs per model with absolute tolerance 0.001 and zero relative tolerance. See the [sweep artifacts](https://github.com/RemakeLive/nnnoiseless-training/tree/main/training/results/variants) for results by case, condition, and model.

## Earlier 12-clip experiments

These results use the original 12 held-out mixtures, not the later 72-mixture grid. Their values are not interchangeable.

| Result | Noisy mix | Built-in | T4 candidate | Balanced |
|---|---:|---:|---:|---:|
| Test SI-SDR, dB | 7.498 | 12.617 | 12.713 | 13.680 |
| Test SNR, dB | 7.500 | 12.950 | 12.984 | 13.923 |
| Test pause residual, dBFS | −37.06 | −61.17 | −65.47 | −65.96 |
| Rust validation loss | — | 0.143702 | 0.080300 | 0.111481 |
| Rust test VAD mean squared error | — | 0.10049 | 0.03973 | 0.04847 |

**T4 fine-tune:** The validation loss dropped by 44.1%, but SI-SDR fell in 9 of 12 test mixtures. One +3.30 dB improvement accounts for most of the small mean gain. The [40-step smoke run](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/smoke.jsonl) and [12,800-step main run](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/t4.jsonl) ran at 44.13 and 57.84 updates/s, respectively. Main-run synchronized training time was 221.291 s, excluding warm-up, CUDA graph capture, validation, and checkpoint writes. Peak allocated/reserved GPU memory was 101.04/176 MiB. Step 7,040 produced the lowest quantized validation loss, and its export matched `best.rnn` byte for byte. See [per-clip audio results](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/audio.json), [parity](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/candidate.json), and [candidate SHA-256](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/candidate.sha256).

**Balanced fine-tune:** The step-960 candidate at gain scale 1.2 was frozen on validation before test ([SHA-256](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/selected.sha256)). On the [held-out run](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/test.json), it won all 12 mixtures in SI-SDR and SNR. Mean improvements were +1.062 and +0.973 dB, with median improvements of +0.582 and +0.567 dB. Pause residual improved in 10 of 12 cases, but rose by 2.154 dB in case 3 and 4.655 dB in case 8. Their total squared errors still fell 6.41% and 15.69%, respectively; a pause can still sound worse despite the overall improvement. See [pause energy](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/pause-cost.json).

The [balanced timing data](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/benchmark.json) compare 24 alternating pairs on the same 240-second validation input with a warm-up per variant. Mean CLI time rose 0.197%, paired median rose 0.296%, median peak RSS remained 4,224 KiB, and the weight file grew by 50 bytes. The 1% budget was met in aggregate, not in every pair. The [Rust/PyTorch check](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/candidate.json) compared 23 outputs per frame on 24 sequences totaling 48,000 frames; the largest absolute candidate error was 2.68 × 10⁻⁵. [The training repeat](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/repeat.jsonl) reproduced the selected hash. In [60 validation remixes](https://github.com/RemakeLive/nnnoiseless-training/blob/main/training/results/balance/remix-scales.jsonl) the final candidate won 59 in both fidelity metrics; these remixes reuse original blocks.

See the [complete training guide](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md) for the cache, selection procedure, exact commands, and publishing constraints.
