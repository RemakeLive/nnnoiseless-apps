#![cfg_attr(
    all(windows, feature = "desktop", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod aec;
mod audio;
#[cfg(any(windows, test))]
mod cables;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(target_os = "linux")]
mod devices;
mod dsp;
#[cfg_attr(windows, path = "windows.rs")]
mod graph;
mod lang;
#[cfg(target_os = "linux")]
mod processor;
use anyhow::{ensure, Result};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::time::Instant;

struct Audio {
    samples: Vec<f32>,
    rate: u32,
}
impl Audio {
    fn read(path: &str) -> Result<Self> {
        let mut wav = WavReader::open(path)?;
        let spec = wav.spec();
        ensure!(
            spec.channels > 0 && spec.sample_rate > 0 && spec.bits_per_sample > 0,
            "invalid WAV"
        );
        let mut samples = match spec.sample_format {
            SampleFormat::Float => wav.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
            SampleFormat::Int => {
                let scale = 2f32.powi(spec.bits_per_sample as i32 - 1);
                wav.samples::<i32>()
                    .map(|v| v.map(|x| x as f32 / scale))
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        ensure!(
            !samples.is_empty() && samples.iter().all(|v| v.is_finite()),
            "empty or invalid audio"
        );
        let channels = spec.channels as usize;
        let frames = samples.len() / channels;
        for i in 0..frames {
            samples[i] = samples[i * channels..(i + 1) * channels]
                .iter()
                .sum::<f32>()
                / channels as f32;
        }
        samples.truncate(frames);
        Ok(Self {
            samples,
            rate: spec.sample_rate,
        })
    }
    fn length(&self) -> usize {
        (self.samples.len() as u64 * 48000).div_ceil(self.rate as u64) as usize
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if args == ["--check-cable"] {
        // Setup distinguishes a missing pair from a failed WASAPI scan.
        if graph::cable_status()?.outgoing.is_none() {
            std::process::exit(2);
        }
        return Ok(());
    }
    if args.is_empty() || (cfg!(windows) && args == ["--start"]) {
        #[cfg(feature = "desktop")]
        return desktop::run();
        #[cfg(not(feature = "desktop"))]
        anyhow::bail!("build with desktop enabled for the GUI");
    }
    ensure!(
        (3..=4).contains(&args.len()) && matches!(args[0].as_str(), "--test" | "--offline"),
        "usage: denoise-tray [--test|--offline input.wav output.wav [rnnoise|tiny|base|small|i10]]"
    );
    let input = Audio::read(&args[1])?;
    let length = input.length();
    let model = args.get(3).map_or("rnnoise", String::as_str);
    let mut pipeline = dsp::Pipeline::new(model, input.rate)?;
    let start = Instant::now();
    let mut samples = if args[0] == "--test" {
        #[cfg(windows)]
        anyhow::bail!("--test requires PipeWire on Linux. Use --offline on Windows.");
        #[cfg(target_os = "linux")]
        graph::test(input, pipeline, model)?
    } else {
        let mut out = Vec::with_capacity(length);
        for block in input.samples.chunks((input.rate / 100).max(1) as usize) {
            pipeline.push(block, false, &mut out)?;
        }
        pipeline.push(&[], true, &mut out)?;
        out
    };
    ensure!(
        length.abs_diff(samples.len()) <= 1,
        "unexpected output length {}",
        samples.len()
    );
    samples.resize(length, 0.);
    let rms = (samples.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / length as f64).sqrt();
    ensure!(rms.is_finite(), "non-finite output");
    eprintln!(
        "frames={length} duration={:.4}s elapsed={:.4}s rms={rms:.6}",
        length as f64 / 48000.,
        start.elapsed().as_secs_f64()
    );
    let mut writer = WavWriter::create(
        &args[2],
        WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        },
    )?;
    for x in samples {
        writer.write_sample((x * 32768.).round() as i16)?;
    }
    writer.finalize()?;
    Ok(())
}
