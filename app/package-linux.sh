#!/usr/bin/env bash
# Run after cargo build --locked --release on an x86_64 Linux host.
set -euo pipefail
cd "$(dirname "$0")"
[[ $(uname -sm) == "Linux x86_64" ]]
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
tag="denoise-tray-v$version"
name="$tag-linux-x86_64"
out=target/package-linux
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/$name/licenses"
install -m755 "${CARGO_TARGET_DIR:-target}/release/denoise-tray" "$work/$name/"
cp README.md LICENSE ../NOTICE ../COPYING "$work/$name/"
cp ../web/public/licenses/{FastEnhancer-MIT.txt,Voice-Isolator-Apache-2.0.txt,models.txt} "$work/$name/licenses/"
tar -czf "$out/$name.tar.gz" -C "$work" "$name"
mkdir "$work/check"
tar -xzf "$out/$name.tar.gz" -C "$work/check"
# Model notices must be self-contained in the extracted distribution.
python3 - "$work/check/$name/licenses" <<'PY'
import re
import sys
from pathlib import Path

licenses = Path(sys.argv[1])
notice = (licenses / "models.txt").read_text(encoding="utf-8")
references = set(re.findall(r"[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*\.txt", notice))
assert {"FastEnhancer-MIT.txt", "Voice-Isolator-Apache-2.0.txt"} <= references
for name in references:
    if not (licenses / name).is_file() or not (licenses / name).stat().st_size:
        raise SystemExit(f"Missing model license notice in archive: {name}")
PY
python3 - "$work/input.wav" <<'PY'
import sys
import wave

with wave.open(sys.argv[1], "wb") as audio:
    audio.setparams((1, 2, 48000, 0, "NONE", ""))
    audio.writeframes(b"\0\0" * 4800)
PY
for model in rnnoise tiny base small i10; do
  "$work/check/$name/denoise-tray" --offline "$work/input.wav" "$work/$model.wav" "$model"
done
cd "$out"
sha256sum "$name.tar.gz" > "$tag-SHA256SUMS.txt"
sha256sum --check "$tag-SHA256SUMS.txt"
