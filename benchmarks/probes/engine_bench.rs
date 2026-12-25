//! Set FASTENHANCER_MODELS and ENGINE_FIXTURES as for tests/engine.rs.
//! cargo run --release --manifest-path benchmarks/probes/Cargo.toml --bin engine_bench -- 9
#[cfg(not(feature = "engine"))]
fn main() {
    eprintln!("Enable --features engine to run this benchmark");
}

#[cfg(feature = "engine")]
fn main() {
    use nnnoiseless::engine::{FrameEngine, DELAY_SAMPLES, HOP};
    use sha2::{Digest, Sha256};
    use std::{env, fs, hint::black_box, path::PathBuf, time::Instant};

    let runs = env::args()
        .nth(1)
        .map_or(9, |s| s.parse::<usize>().unwrap());
    assert!(runs > 0);
    let read =
        |dir, name: &str| fs::read(PathBuf::from(env::var_os(dir).expect(dir)).join(name)).unwrap();
    let model = read("FASTENHANCER_MODELS", "large.onnx");
    let bytes = read("ENGINE_FIXTURES", "p257_001.f32");
    let (samples, tail) = bytes.as_chunks::<4>();
    assert!(tail.is_empty());
    let mut pcm: Vec<_> = samples.iter().copied().map(f32::from_le_bytes).collect();
    pcm.resize((pcm.len() + DELAY_SAMPLES).next_multiple_of(HOP), 0.);
    let frames = pcm.as_chunks::<HOP>().0;
    let mut out = vec![[0.; HOP]; frames.len()];
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    let mut digest = None;
    for _ in 0..runs {
        // Cold means first hop of a freshly loaded instance, excluding load.
        let mut engine = FrameEngine::from_bytes(&model).unwrap();
        let start = Instant::now();
        engine.process_frame(&frames[0], &mut out[0]);
        cold.push(start.elapsed().as_secs_f64() * 1e3);
        black_box(&out[0]);
        for frame in &frames[1..32] {
            engine.process_frame(frame, black_box(&mut out[0]));
        }
        engine.state.reset();
        let start = Instant::now();
        for (x, y) in frames.iter().zip(&mut out) {
            engine.process_frame(x, y);
        }
        warm.push(start.elapsed().as_secs_f64() * 1e3 / frames.len() as f64);
        // Compare every raw sample and final cache bit outside the timed loop.
        let mut hash = Sha256::new();
        for x in out
            .iter()
            .flatten()
            .chain(engine.state.caches().into_iter().flatten())
        {
            hash.update(x.to_le_bytes());
        }
        let result = hash.finalize();
        assert_eq!(*digest.get_or_insert(result), result);
    }
    println!("{} hops, SHA-256 {:x}", frames.len(), digest.unwrap());
    for (name, mut times) in [("cold", cold), ("warm", warm)] {
        println!("{name} ms/frame {times:.5?}");
        times.sort_by(f64::total_cmp);
        println!(
            "{name} median {:.5}",
            (times[(runs - 1) / 2] + times[runs / 2]) * 0.5
        );
    }
}
