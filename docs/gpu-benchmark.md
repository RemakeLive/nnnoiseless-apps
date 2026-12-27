# Experimental RNNoise inference on Vulkan

[Documentation index](README.md)

Keep the CPU for live mono denoising. On a Tesla T4 the Vulkan prototype was **10.63× slower** when every mono frame required a separate submit and readback. With many independent streams, it was **1.65× faster** at 32 streams and **2.58× faster** at 128 streams than eight SIMD CPU threads for the base model. These are **RNN-stage** timings, including host transfers, not end-to-end audio speedups.

The [standalone prototype](../gpu) has its own lockfile and is not part of the crate's normal API. It starts at precomputed features and ends at 22 gains plus one voice-activity output. It excludes feature extraction, FFT, filtering, synthesis, audio I/O, and the time to fill a batch.

## Batch timing

Medians are milliseconds per batch of B independent sequences, 128 frames each. The base model is 24/24/48/96 (v1). Large is 24/24/48/160 (v2). The speedup divides the best applicable reference (one CPU thread for mono, eight for batches) by the GPU time.

| Model | B | CPU 1 thread | CPU 8 threads | Vulkan | Speedup |
|---|---:|---:|---:|---:|---:|
| Base | 1 | 1.661 | — | 4.786 | 0.35× |
| Base | 8 | 13.931 | 2.541 | 4.751 | 0.53× |
| Base | 32 | 55.324 | 8.316 | 5.050 | 1.65× |
| Base | 128 | 228.438 | 33.021 | 12.776 | 2.58× |
| Large | 1 | 3.029 | — | 6.902 | 0.44× |
| Large | 8 | 24.456 | 5.594 | 5.733 | 0.98× |
| Large | 32 | 97.717 | 16.007 | 13.479 | 1.19× |
| Large | 128 | 396.838 | 55.766 | 29.597 | 1.88× |

Batch 32 was the first tested configuration in which Vulkan beat eight CPU threads in all three processes for both models. Intermediate batch sizes were not measured. At batch 128 the large-model GPU process medians ranged from 29.291 to 46.828 ms; aggregate ratios use pooled samples, not the median of process ratios.

## Mono streaming and accuracy

Each streamed frame transmits 42 f32 features, updates resident recurrent state, and retrieves 23 outputs synchronously. The sequence total is divided by 128, rather than measuring audio callback deadlines or queue latency.

| Model | CPU µs/frame | Vulkan µs/frame (one submit per frame) | Vulkan µs/frame (one submit per sequence) |
|---|---:|---:|---:|
| Base | 13.144 | 139.699 | 37.387 |
| Large | 24.791 | 147.203 | 53.924 |

Waiting to batch 128 frames of a single live stream accumulates 1.28 s of audio and does not remove recurrent dependencies. Offloading is relevant only for enough independent streams with batching latency to spare. Measure the entire audio pipeline before adopting it.

On 12 complete validation sequences of 2,000 frames each, checked from zero state, the peak absolute GPU/CPU f32 output difference was 3.2783 × 10⁻⁶ for base and 2.6226 × 10⁻⁶ for large (552,000 outputs per model). The test fails on nonfinite values, peak error above 10⁻³, or mean error above 10⁻⁵. These are numerical parity criteria, not acoustic quality metrics.

## Method

- Ubuntu 22.04.5 LTS; eight logical Xeon Platinum 8259CL CPUs; Rust 1.100.0; release profile with thin LTO; no custom flags or CPU affinity. The [adapter](../gpu/src/cpu.rs) uses the same Rust RNN and AVX2+FMA kernel as the crate, and a persistent Rayon thread pool for parallel batches.
- Tesla T4; NVIDIA Vulkan driver 580.196.07; device API 1.4.312; wgpu 26.0.1. The prototype requires a discrete Vulkan adapter, not CUDA or software Vulkan. Headless execution avoids the X11 `BadMatch` observed during driver inspection. The [shader](../gpu/src/rnn.wgsl) uses one workgroup per independent sequence and limits each layer width to 256. Weights are expanded to f32 at load time and stay resident.
- Inputs come from 128 disjoint 128-frame segments of the 12 original validation sequences. Segment i begins at frame `128 * floor(i / 12)` of sequence `i mod 12`, using zero-based indices. A B-stream batch uses the first B segments. No held-out test audio was used.
- Timing begins with prepared features in host memory and ends when the outputs return to host memory. It includes upload, command submission, compute, readback, and synchronization, but excludes weight loading, startup, input preparation, and verification. Workloads do not overlap.
- Three processes per model, alternated between models; three warm-ups and 15 timed runs per case, rotating method order. Each aggregate method/case uses 45 samples without exclusions. The [recorded CSVs](../gpu/results) also include numerical checks.

## Reproduce

The archived results can be regenerated without a GPU or the training cache:

```bash
python3 gpu/summary.py gpu/results
```

To collect new measurements, build with a Vulkan SDK/driver available and use the exact validation cache from the [training guide](https://github.com/RemakeLive/nnnoiseless-training/blob/main/docs/training.md#prepare-the-original-cache). Verify the cache and model hashes before comparing. Adjust the ICD path to your installation, and write a separate output directory.

```bash
set -o errexit -o pipefail
unset DISPLAY
export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/nvidia_icd.json
export XDG_RUNTIME_DIR="$PWD/gpu/target/xdg"
mkdir -m 700 -p "$XDG_RUNTIME_DIR"
export RAYON_NUM_THREADS=8
cache="$PWD/../nnnoiseless-training/training/cache/val.f32"
out=$(mktemp -d gpu/target/benchmark.XXXXXX)
rustc -V
lscpu
nvidia-smi
vulkaninfo --summary
sha256sum ../nnnoiseless/src/weights.rnn ../nnnoiseless/src/presets/variant-large.rnn "$cache"
cargo build --manifest-path gpu/Cargo.toml --release --locked
bin=gpu/target/release/rnnoise-gpu-bench
for i in 1 2 3; do
    "$bin" ../nnnoiseless/src/weights.rnn "$cache" > "$out/base-$i.csv"
    "$bin" ../nnnoiseless/src/presets/variant-large.rnn "$cache" > "$out/large-$i.csv"
done
python3 gpu/summary.py "$out"
nvidia-smi
```

| Input | Expected SHA-256 |
|---|---|
| `../nnnoiseless/src/weights.rnn` | `e6de5fbfadf7ec91d1b24d6a6ccfd0290cb4d8bf555c5eab3ce41506f67a58b1` |
| `../nnnoiseless/src/presets/variant-large.rnn` | `40a0bb76ccff3187ac65b0245070ff301e8c247725e0d9e76d1072b3974cb92f` |
| `val.f32` | `e1c5acd1c8d757d8777d964f170a0abb67390474b5050d4f9be6e139d028922f` |
