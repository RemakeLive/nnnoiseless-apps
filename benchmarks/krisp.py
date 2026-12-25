"""Compare one local denoiser with raw audio and published Krisp VI output."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
from importlib.metadata import version
import json
import os
from pathlib import Path
import platform
import resource
from queue import Empty, SimpleQueue
import subprocess
import sys
from time import perf_counter

import numpy as np
import onnxruntime as ort
from faster_whisper import WhisperModel
from jiwer import process_words, transforms

from probe import ROOT

RAW = ("Krisp-AI/VoiceIsolation-Benchmark-Dataset", "626bac8ca07fb9b4846d4f62d27c321753160b36")
PROCESSED = ("Krisp-AI/VoiceIsolation-Benchmark-Dataset-Processed", "8759715197e39e0356125e3f3197a9854c38fa60")
ASR = ("Systran/faster-whisper-tiny.en", "0d3d19a32d3338f10357c0889762bd8d64bbdeba")
SCENARIOS = ("call_center", "phone_calls", "work")
NORMALIZE = transforms.Compose([
    transforms.ToLowerCase(),
    transforms.SubstituteRegexes({r"[^a-z0-9' ]+": " "}),
    transforms.ReduceToListOfListOfWords(),
])


def fetch(cache, source, name, dataset=True):
    repo, revision = source
    target = cache / repo / revision / name
    if not target.is_file():
        target.parent.mkdir(parents=True, exist_ok=True)
        prefix = "datasets/" if dataset else ""
        url = f"https://huggingface.co/{prefix}{repo}/resolve/{revision}/{name}"
        partial = target.with_suffix(target.suffix + f".{os.getpid()}.part")
        try:
            subprocess.run(["curl", "-fsSL", "--retry", "3", "--max-time", "180",
                            "-o", str(partial), url], check=True)
            partial.replace(target)
        finally:
            partial.unlink(missing_ok=True)
    return target


def metadata(cache, source, scenario):
    path = fetch(cache, source, f"{scenario}/metadata.jsonl")
    return [json.loads(line) for line in path.read_text().splitlines() if line]


def resample(source, rate, input_args):
    audio = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-threads", "1", "-filter_threads", "1", *input_args,
         "-ac", "1", "-ar", str(rate), "-f", "f32le", "pipe:1"],
        input=source, stdout=subprocess.PIPE, check=True,
    ).stdout
    return np.frombuffer(audio, dtype="<f4")


def decode(path, rate):
    return resample(None, rate, ["-i", str(path)])


def align_rate(samples, from_rate):
    return resample(samples.astype("<f4", copy=False).tobytes(), 16000,
                    ["-f", "f32le", "-ar", str(from_rate), "-ac", "1", "-i", "pipe:0"])


def word_counts(reference, hypothesis):
    result = process_words(reference, hypothesis, reference_transform=NORMALIZE,
                           hypothesis_transform=NORMALIZE)
    return Counter(substitutions=result.substitutions, deletions=result.deletions,
                   insertions=result.insertions,
                   reference_words=result.hits + result.substitutions + result.deletions)


def transcribe(asr, audio, row):
    start = perf_counter()
    segments, _ = asr.transcribe(audio, language="en", beam_size=1, word_timestamps=True,
                                 condition_on_previous_text=False, vad_filter=False)
    words = [((word.start + word.end) / 2, word.word)
             for segment in segments for word in segment.words]
    elapsed = perf_counter() - start
    transcript = "".join(word for _, word in words).strip()
    counts = {"full": word_counts(row["full_transcript"], transcript), "mix": Counter(),
              "secondary": Counter()}
    for segment in row["segments"]:
        label = segment["label"]
        if label not in ("mix", "secondary"):
            continue
        begin, end = segment["start"], segment["end"]
        hypothesis = "".join(word for center, word in words if begin <= center < end)
        if label == "mix":
            counts[label].update(word_counts(segment["text"] or "", hypothesis))
        else:
            counts[label].update(words=len(NORMALIZE(hypothesis)[0]), seconds=end - begin)
    return {"transcript": transcript, "counts": counts, "asr_seconds": elapsed}


def summarize(rows):
    summary = {}
    for name in rows[0]["variants"]:
        variants = [row["variants"][name] for row in rows]
        scores = {}
        for metric in ("full", "mix", "secondary"):
            total = Counter()
            for variant in variants:
                total.update(variant["counts"][metric])
            if metric == "secondary":
                score = 60 * total["words"] / total["seconds"] if total["seconds"] else None
                scores["secondary_words_per_minute"] = score
            else:
                errors = sum(total[key] for key in ("insertions", "deletions", "substitutions"))
                scores[f"{metric}_wer"] = errors / total["reference_words"] if total["reference_words"] else None
            scores[f"{metric}_counts"] = dict(total)
        seconds = sum(row["audio_seconds"] for row in rows)
        scores["asr_rtf"] = sum(v["asr_seconds"] for v in variants) / seconds
        if "denoise_seconds" in variants[0]:
            scores["denoise_rtf"] = sum(v["denoise_seconds"] for v in variants) / seconds
        summary[name] = scores
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/nnnoiseless-krisp")
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--checkpoint-dir", type=Path,
                        help="save completed recordings and resume from this directory")
    parser.add_argument("--workers", type=int, choices=range(1, 11), default=1,
                        help="simultaneous recordings with one inference thread each")
    sample = parser.add_mutually_exclusive_group()
    sample.add_argument("--per-scenario", type=int, default=2)
    sample.add_argument("--full", action="store_true")
    parser.add_argument("--model", default="nano", choices=("nano", "base", "mini",
                        "large", "rb50", "rc05"))
    parser.add_argument("--probe", default="rust", choices=("rust", "python"),
                        help="rust uses the compiled platform_probe example; python uses "
                             "onnxruntime with the fastenhancer-students streaming module")
    parser.add_argument("--students", type=Path,
                        help="fastenhancer-students checkout, required with --probe python")
    args = parser.parse_args()
    if args.per_scenario < 1:
        parser.error("--per-scenario must be positive")
    if args.probe == "python":
        if args.students is None:
            parser.error("--probe python requires --students")
        streaming = args.students / "scripts/streaming.py"
        digest = hashlib.sha256(streaming.read_bytes()).hexdigest()
        pinned = "78d82361bcac74991e089cd572a08e49cbebcea76df9b7f5381bd7c6d87744d2"
        if digest != pinned:
            parser.error(f"streaming.py sha256 {digest} differs from pinned {pinned}")
        sys.path.insert(0, str(args.students.resolve() / "scripts"))
        from probe_py import probe
        probe_file = ROOT / "benchmarks/probe_py.py"
    else:
        from probe import probe
        probe_file = ROOT / "benchmarks/probes/target/release/platform_probe"
    graph = ROOT / "web/public/models" / f"{args.model}.onnx"
    checksum = hashlib.sha256(graph.read_bytes()).hexdigest()
    if "ORT_DYLIB_PATH" not in os.environ:
        runtime = Path(ort.__file__).parent / "capi"
        os.environ["ORT_DYLIB_PATH"] = str(next(runtime.glob("libonnxruntime.so.*")))
    catalog = {scenario: metadata(args.cache, RAW, scenario) for scenario in SCENARIOS}
    # Work sample 228 has an extra directory in the published metadata.
    enhanced = {
        (scenario, row["sample_id"]): row["file_name"].removeprefix("standard/")
        for scenario in SCENARIOS for row in metadata(args.cache, PROCESSED, scenario)
        if row["voice_isolation_model"] == "VI 2.5 Default"
    }
    asr_path = None
    for name in ("config.json", "model.bin", "tokenizer.json", "vocabulary.txt"):
        asr_path = fetch(args.cache, ASR, name, dataset=False).parent
    asr = WhisperModel(str(asr_path), device="cpu", compute_type="int8",
                       cpu_threads=1, num_workers=args.workers)
    jobs = []
    for scenario, items in catalog.items():
        count = len(items) if args.full else min(args.per_scenario, len(items))
        jobs.extend((scenario, items[(2 * index + 1) * len(items) // (2 * count)])
                    for index in range(count))

    checkpoint = args.checkpoint_dir
    if checkpoint:
        config = json.dumps(dict(raw=RAW, processed=PROCESSED, asr=ASR, graph=checksum,
                                 model=args.model,
                                 runner=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                                 probe=hashlib.sha256(probe_file.read_bytes()).hexdigest(),
                                 versions={name: version(name) for name in
                                           ("ctranslate2", "faster-whisper", "jiwer", "onnxruntime")}),
                            sort_keys=True)
        checkpoint.mkdir(parents=True, exist_ok=True)
        manifest = checkpoint / "config.json"
        if manifest.exists() and manifest.read_text() != config:
            parser.error("checkpoint configuration differs from this run")
        manifest.write_text(config)

    resumed = []
    pending = SimpleQueue()
    for job in sorted(jobs, key=lambda job: max(
            (segment["end"] for segment in job[1]["segments"]), default=0), reverse=True):
        scenario, row = job
        saved = checkpoint / f"{scenario}-{row['id']}.json" if checkpoint else None
        if saved and saved.exists():
            resumed.append(json.loads(saved.read_text()))
        else:
            pending.put(job)

    def run_worker():
        rows = []
        with probe(args.model) as (_, denoise):
            denoise(np.zeros(48000, dtype=np.float32))
            while True:
                try:
                    scenario, row = pending.get_nowait()
                except Empty:
                    break
                sample_id = row["id"]
                start = perf_counter()
                raw = fetch(args.cache, RAW, f"{scenario}/{row['file_name']}")
                processed = fetch(args.cache, PROCESSED, f"{scenario}/{enhanced[scenario, sample_id]}")
                download_seconds = perf_counter() - start
                start = perf_counter()
                input_audio = decode(raw, 48000)
                isolated, elapsed_ms = denoise(input_audio)
                variants = {
                    "raw": transcribe(asr, decode(raw, 16000), row),
                    args.model: transcribe(asr, align_rate(isolated, 48000), row),
                    "krisp_default": transcribe(asr, decode(processed, 16000), row),
                }
                variants[args.model]["denoise_seconds"] = elapsed_ms / 1000
                seconds = perf_counter() - start
                result = dict(scenario=scenario, id=sample_id, audio_seconds=len(input_audio) / 48000,
                              processing_seconds=seconds, download_seconds=download_seconds,
                              workers=args.workers, variants=variants)
                if checkpoint:
                    saved = checkpoint / f"{scenario}-{sample_id}.json"
                    partial = saved.with_suffix(".part")
                    partial.write_text(json.dumps(result, allow_nan=False))
                    partial.replace(saved)
                rows.append(result)
                print(f"{scenario}/{sample_id}: {seconds:.1f}s processing, "
                      f"{download_seconds:.1f}s fetching", flush=True)

        return rows

    start = perf_counter()
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        workers = [pool.submit(run_worker) for _ in range(min(args.workers, len(jobs) - len(resumed)))]
        rows = [row for worker in workers for row in worker.result()]
    wall_seconds = perf_counter() - start
    rows.extend(resumed)
    job_order = {(scenario, row["id"]): index for index, (scenario, row) in enumerate(jobs)}
    rows.sort(key=lambda row: job_order[row["scenario"], row["id"]])
    worker_seconds = sum(row["processing_seconds"] for row in rows)
    download_worker_seconds = sum(row["download_seconds"] for row in rows)
    # Downloads can overlap other jobs; use the measured scheduling factor only for cached input.
    cached = download_worker_seconds < 1
    scheduling_factor = wall_seconds / worker_seconds if cached and not resumed else 1 / args.workers
    by_scenario = {name: [row for row in rows if row["scenario"] == name] for name in SCENARIOS}
    estimated = sum(sum(row["processing_seconds"] for row in subset) * len(catalog[name]) / len(subset)
                    for name, subset in by_scenario.items())
    report = dict(raw=RAW, processed=PROCESSED, asr=ASR, denoiser=args.model, sha256=checksum,
                  platform=platform.platform(), cpu_threads=1, full=args.full, recording_count=len(rows),
                  versions={name: version(name) for name in
                            ("faster-whisper", "ctranslate2", "jiwer", "onnxruntime")},
                  peak_rss_kib={name: resource.getrusage(scope).ru_maxrss for name, scope in
                                (("runner", resource.RUSAGE_SELF), ("child", resource.RUSAGE_CHILDREN))},
                  workers=args.workers, wall_seconds=wall_seconds, cached_timing=cached,
                  resumed_recordings=len(resumed),
                  recordings_by_worker_count=dict(Counter(row['workers'] for row in rows)),
                  estimated_full_processing_seconds=estimated * scheduling_factor,
                  overall=summarize(rows),
                  by_scenario={name: summarize(subset) for name, subset in by_scenario.items()},
                  recordings=rows)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
    print(f"Full corpus estimate: {estimated * scheduling_factor / 60:.1f} minutes excluding downloads", flush=True)


if __name__ == "__main__":
    main()
