# nnnoiseless-apps

Web demo, desktop apps, and benchmarks for the `nnnoiseless` crate.
Split out of the former monorepo; all components here consume the
Git revision pinned in the Cargo manifests.

## Layout

| Path | What |
| --- | --- |
| `web/` | Browser studio (Vue + Vite + WebAssembly), comparison page, model/audio assets in `web/public/` |
| `engine/` | npm wrapper sources for the packaged browser engine (`scripts/package-engine.sh`) |
| [`app/pcm/`](app/pcm/) | Device-independent Rust voice filter for plugin hosts |
| [`serein/`](serein/) | Noiseless settings plugin and optional native call filter adapter |
| `app/` | `denoise-tray` — Linux PipeWire tray app (FLTK) |
| `gui/` | Iced desktop GUI workspace (app/core/engine/widgets/tokens crates) |
| `benchmarks/` | CPU/methodology benchmark scripts, the `native_probe` binary, probes (`benchmarks/probes/`), and the dependency-free `denoise` bench |
| `benches/` | Criterion benches and the CLI timing script |
| `gpu/` | Vulkan/WGPU batch-inference prototype |
| `docs/benchmarks/` | Frozen measured benchmark data read by the web comparison tests |
| `scripts/` | Demo/tour audio generation and engine packaging |

## Build quick list

Cargo fetches the pinned crate automatically.

```sh
# Web (builds three WASM variants from the pinned crate, then tests)
cd web && npm install && npm run build

# Engine npm tarball
sh scripts/package-engine.sh

# Desktop GUI
cargo build --manifest-path gui/Cargo.toml

# Tray app
cargo build --manifest-path app/Cargo.toml

# Benchmarks
cargo build --release --manifest-path benchmarks/Cargo.toml
cargo bench --manifest-path benchmarks/Cargo.toml --bench denoise
```

Model files for the web demo and engine package live in
`web/public/models/`; benchmark probes find them relative to this repo
root (override with `NNNOISELESS_MODELS_DIR`). The six deployed ONNX aliases are listed in [model notices](web/public/licenses/models.txt). The `large` alias is the i10 student, not tono9. Native model training, teacher/student lineage, dataset provenance and licensing are documented in [nnnoiseless-training](https://github.com/RemakeLive/nnnoiseless-training).

## Licensing

MIT (see `web/LICENSE` and `app/LICENSE`); retain the root `NOTICE` for
credit. The `nnnoiseless` crate itself is BSD-3-Clause (root `COPYING`
here is the upstream crate text, also shipped in the engine tarball). FastEnhancer
student ONNX models carry their upstream MIT terms (see
`web/public/licenses/`).
