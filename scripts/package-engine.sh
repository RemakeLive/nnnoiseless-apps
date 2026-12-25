#!/bin/sh
# Package the pure-Rust large engine for browser consumers into dist/:
#   nnnoiseless-engine-<version>.tar.gz  npm-ready wasm package with models
# Usage: scripts/package-engine.sh [version]   (default: Cargo.toml version)
set -eu

cd "$(dirname "$0")/.."
CRATE=$(node scripts/crate-dir.mjs)
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$CRATE/Cargo.toml" | head -1)}"

# npm rejects the manifest unless the version is valid semver; fail before
# building instead of publishing an uninstallable artifact.
case "$VERSION" in
    *[!0-9A-Za-z.-]*) echo "invalid version characters: $VERSION" >&2; exit 1 ;;
esac
echo "$VERSION" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' \
    || { echo "not valid semver: $VERSION" >&2; exit 1; }
NAME="nnnoiseless-engine"
WORK="$PWD/target/engine-package"
DIST="dist"

rm -rf "$WORK"
mkdir -p "$WORK/pkg" "$DIST"

# relaxed-simd is required by the engine kernels; browsers without it fail at
# instantiation time and init() rejects, as documented.
( cd "$CRATE" && RUSTFLAGS="-C target-feature=+simd128,+relaxed-simd" wasm-pack build \
    --target web --out-dir "$WORK/pkg" \
    --no-default-features --features wasm,engine )

PKG="$WORK/$NAME"
mkdir -p "$PKG/models"
cp "$WORK/pkg/nnnoiseless.js" "$WORK/pkg/nnnoiseless_bg.wasm" \
   "$WORK/pkg/nnnoiseless.d.ts" "$WORK/pkg/nnnoiseless_bg.wasm.d.ts" "$PKG/"
cp engine/index.js engine/index.d.ts "$PKG/"
cp engine/README.md "$PKG/README.md"
cp COPYING "$PKG/" 2>/dev/null || true
cp NOTICE "$PKG/" 2>/dev/null || true
cp web/public/models/*.onnx "$PKG/models/"
mkdir -p "$PKG/licenses"
cp web/public/licenses/*.txt "$PKG/licenses/"

cat > "$PKG/package.json" <<EOF
{
  "name": "$NAME",
  "version": "$VERSION",
  "type": "module",
  "description": "Dependency-free pure-Rust speech denoising engine for the browser (WebAssembly)",
  "license": "BSD-3-Clause",
  "main": "index.js",
  "module": "index.js",
  "types": "index.d.ts",
  "files": [
    "index.js",
    "index.d.ts",
    "nnnoiseless.js",
    "nnnoiseless.d.ts",
    "nnnoiseless_bg.wasm",
    "nnnoiseless_bg.wasm.d.ts",
    "models/",
    "licenses/",
    "COPYING",
    "NOTICE"
  ],
  "sideEffects": false
}
EOF

tar czf "$DIST/$NAME-$VERSION.tar.gz" -C "$WORK" "$NAME"
echo "$DIST/$NAME-$VERSION.tar.gz"
ls -la "$DIST/$NAME-$VERSION.tar.gz" | awk '{print $5 " bytes"}'
