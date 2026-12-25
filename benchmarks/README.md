# Offline comparison tools

`compare.py` creates the measured BC-250 report shown under
[Model comparison](../docs/comparison.md). It does not capture, upload,
or retain audio. Its input files are downloaded separately.
`prepare-published.py` prepares a distinct report of the published
VoiceBank and internal room tests.

For the dashboard's four additional p257 scores and nine-model room
comparison, see the [studio runner and results](../docs/benchmarks/README.md).

## Method

- Four two-second excerpts of recorded English utterances from a single
  speaker in the pinned LibriSpeech dev-clean excerpt, CC BY 4.0.
  LibriSpeech is credited to Vassil Panayotov, Guoguo Chen, Daniel Povey,
  and Sanjeev Khudanpur. FFmpeg resamples to 48 kHz,
  peak normalization is applied, and 250 ms is added for the room tail.
- Four identical conditions for each model: clean, fan-like noise at
  0 dB SNR, keyboard-like transients at 5 dB SNR, and a six-tap simulated
  room. Noise and echoes are generated with deterministic Python code.
  This is a diagnostic fixture, not a real microphone session.
- The native probe uses the default release-mode Rust model. It times
  calls to `process_frame` using 48 kHz, PCM16-scale float frames, and
  converts back to normalized floats before quality measurement. The
  student probe uses the published stateful ONNX exports with one CPU
  execution thread and validates the file hashes. The native probe was built
  with Rust 1.100.1; the fixture was resampled with FFmpeg 9.1.
- Wall times measure processing loops only, after model initialization and
  decoding. They include runtime overhead; input and output file I/O is
  excluded. Each model gets a short warm-up. For each condition, the report takes a median across clips
  of the per-clip median of the repeated runs. RTF is that clip's wall
  time divided by its duration before aggregation. Frame percentile
  timings pool the actual calls across clips, conditions, and repeats.
- Model output is aligned by each algorithm's declared delay, then
  compared to the dry reference with zero-mean SI-SDR. No additional delay
  search or output normalization is done. An exact match has no finite
  SI-SDR; use `null` instead of an artificial improvement number. Reported
  clipping counts samples at or above full scale, before PCM export.
- The BC-250 run used one logical CPU on a shared desktop. Timings
  are indicative. Reported delays are algorithmic, not capture-to-playback
  latency. No microphone was accessed and no blind listening test was run.

See the [commands](../docs/comparison.md#reproduce-the-local-report) to
regenerate the JSON. Use `python -m unittest discover -s benchmarks` for
the lightweight fixture and metric tests.

## Krisp Voice Isolation comparison on CPU

The runner compares the original recordings, one local FastEnhancer ONNX
preset, and the published Krisp VI 2.5 Default WAVs on the same recordings.
It uses Faster Whisper Tiny.en INT8 locally, with one inference thread per worker. The default runs
one recording at a time. Downloads are public and cached by revision.
The [source recordings][krisp-raw] and [processed WAVs][krisp-processed]
are licensed CC BY-NC 4.0.

From the repository root on Linux, with Rust, Python, FFmpeg and curl installed:

```sh
python -m venv ~/.cache/nnnoiseless-krisp/venv
~/.cache/nnnoiseless-krisp/venv/bin/pip install -r benchmarks/requirements-krisp.txt
CARGO_BUILD_JOBS=2 nice -n 10 cargo build --release --locked --manifest-path benchmarks/probes/Cargo.toml --bin platform_probe
nice -n 10 env OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 \
  ~/.cache/nnnoiseless-krisp/venv/bin/python benchmarks/krisp.py \
  --model nano --report ~/.cache/nnnoiseless-krisp/nano-pilot.json
```

The default pilot samples two recordings per scenario spread across the
dataset listing. Increase coverage with `--per-scenario 6`, or pass
`--full` for all 265 recordings and choose a separate report path. The
time estimate scales each scenario's mean measured processing time to
that scenario's file count. Use `--workers 2` to process two independent
recordings at once. The option accepts one through ten workers. Workers
take recordings from a shared queue, starting with the longest annotated
recordings. Each worker has its own Rust ONNX session and resets state for
each recording. The local ASR allows the same number of simultaneous
transcriptions, with one compute thread each. This preserves the same
decoding settings as the serial run. Whisper's sampling fallback can
produce different transcripts across runs, so keep the worker count fixed
when comparing reports.

By default the runner drives the Rust `platform_probe` binary
(`--probe rust`). Models without native probe support (such as the duo
speaker-isolation models large, rb50, and rc05) run through the
pure-python onnxruntime streaming probe instead: pass `--probe python`
with `--students <path>` pointing at a fastenhancer-students checkout.
The runner verifies its `scripts/streaming.py` against a pinned SHA-256
before importing it, the same pattern `studio.py` uses. The
30-recording duo sample in `docs/benchmarks/duo/` used
`--per-scenario 10` with this probe.

Run the pilot once to populate the cache and repeat it with the desired
worker count to measure wall-clock speedup. A cached pilot uses the
observed ratio of wall time to summed job time for the full-corpus
estimate. A run with downloads uses the requested worker count for an
idealized estimate instead. The estimate excludes downloads, setup and
the initial build. Pass `--checkpoint-dir` with a dedicated path to save
one result per completed recording. Rerun with the same directory and
configuration to resume after an interruption. Use a larger cached pilot if the estimate drives a
scheduling decision.

The runner denoises whole recordings at 48 kHz and passes mono 16 kHz
audio to the same transcriber for every variant. The report contains
corpus WER, WER for labeled overlapping speech, recognized words per minute
during secondary-only speech, and per-recording transcripts and timings.
Words are assigned to annotated segments by timestamp midpoint. WER uses
lowercase text with punctuation removed except apostrophes. Secondary
words can include ASR hallucinations. The denoiser RTF measures the local
Rust processing call. Krisp timings cover local ASR of the published WAVs.
These scores use a local ASR configuration distinct from the published
leaderboard.

[krisp-raw]: https://huggingface.co/datasets/Krisp-AI/VoiceIsolation-Benchmark-Dataset
[krisp-processed]: https://huggingface.co/datasets/Krisp-AI/VoiceIsolation-Benchmark-Dataset-Processed
