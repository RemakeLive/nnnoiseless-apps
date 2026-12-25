//! Local benchmark bridge. Each request is an independent 48 kHz mono clip.
//! Little-endian protocol: u32 sample count, f32 samples. Reply: u64 ns, f32 output.
use nnnoiseless::{denoise_offline, DenoiseParams, FastEnhancer, FastEnhancerPreset};
use std::io::{self, Read, Write};
use std::{
    env,
    path::{Path, PathBuf},
    time::Instant,
};

/// The probe binary lives at benchmarks/probes/target/<profile>/ but the
/// Python launchers run it with cwd = apps repo root, so anchor the
/// default at the executable location and fall back to the repo-root
/// relative path.
fn default_models_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        for ancestor in exe.ancestors() {
            let candidate = ancestor.join("web/public/models");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    Path::new("web/public/models").to_path_buf()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let name = env::args().nth(1).ok_or("expected a model name")?;
    let models: PathBuf = env::var_os("NNNOISELESS_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_models_dir);
    let mut student = if name == "RNNoise" {
        None
    } else {
        let preset: FastEnhancerPreset = name.parse()?;
        Some(FastEnhancer::from_path(
            preset,
            models.join(format!("{name}.onnx")),
        )?)
    };
    let mut reader = io::stdin().lock();
    let mut writer = io::stdout().lock();
    loop {
        let mut size = [0; 4];
        if reader.read(&mut size[..1])? == 0 {
            break;
        }
        reader.read_exact(&mut size[1..])?;
        let n = u32::from_le_bytes(size) as usize;
        if n == 0 || n > 48000 * 10 * 60 {
            return Err("invalid clip length".into());
        }
        let mut bytes = vec![0; n * 4];
        reader.read_exact(&mut bytes)?;
        let samples: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let start = Instant::now();
        let output = if let Some(model) = &mut student {
            model.reset();
            let mut out = Vec::with_capacity(n + 1024);
            model.process(&samples, &mut out)?;
            model.finish(&mut out)?;
            out
        } else {
            let scaled: Vec<_> = samples.iter().map(|x| x * 32768.).collect();
            denoise_offline(DenoiseParams::default(), &scaled)
                .into_iter()
                .map(|x| x / 32768.)
                .collect()
        };
        let ns = start.elapsed().as_nanos() as u64;
        if output.len() != n || !output.iter().all(|x| x.is_finite()) {
            return Err("invalid model output".into());
        }
        for (chunk, sample) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(output) {
            chunk.copy_from_slice(&sample.to_le_bytes());
        }
        writer.write_all(&ns.to_le_bytes())?;
        writer.write_all(&bytes)?;
        writer.flush()?;
    }
    Ok(())
}
