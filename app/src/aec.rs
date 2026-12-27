//! Optional acoustic echo cancellation. The playback monitor is a read-only
//! reference: it is never mixed into the microphone or played again.
use anyhow::Result;
use sonora::config::EchoCanceller as EchoConfig;
use sonora::{AudioProcessing, Config, StreamConfig};

pub const FRAME: usize = 480;
const RATE: u32 = 48_000;

pub struct EchoCanceller {
    apm: AudioProcessing,
    mic: Vec<f32>,
    far: Vec<f32>,
    render: Vec<f32>,
    capture: Vec<f32>,
}

impl EchoCanceller {
    pub fn new() -> Result<Self> {
        let config = Config {
            echo_canceller: Some(EchoConfig::default()),
            noise_suppression: None,
            gain_controller2: None,
            high_pass_filter: None,
            ..Default::default()
        };
        let mut apm = AudioProcessing::builder()
            .config(config)
            .capture_config(StreamConfig::new(RATE, 1))
            .render_config(StreamConfig::new(RATE, 1))
            .build();
        // Typical speaker path. AEC3 still tracks delay around this hint.
        let _ = apm.set_stream_delay_ms(40);
        Ok(Self {
            apm,
            mic: Vec::with_capacity(FRAME * 2),
            far: Vec::with_capacity(FRAME * 2),
            render: vec![0.; FRAME],
            capture: vec![0.; FRAME],
        })
    }

    /// Cancel echo in `mic` using the playback reference.
    ///
    /// `reference = None` means the monitor stream is missing: microphone
    /// samples pass through immediately. An empty slice means no new render
    /// samples arrived this iteration; capture must never wait for playback.
    pub fn process(&mut self, mic: &[f32], reference: Option<&[f32]>, out: &mut Vec<f32>) {
        out.clear();
        let Some(reference) = reference else {
            // Pending sub-frame capture must not disappear when the
            // monitor is disconnected or temporarily unavailable.
            out.append(&mut self.mic);
            self.far.clear();
            out.extend_from_slice(mic);
            return;
        };
        self.mic.extend_from_slice(mic);
        self.far.extend_from_slice(reference);
        let mut mic_processed = 0;
        let mut far_processed = 0;
        // When both streams provide batches, preserve their interleaved
        // frame order. When only one supplies data, advance it independently:
        // AEC3 owns render history and delay alignment, not our input FIFO.
        while self.mic.len() - mic_processed >= FRAME || self.far.len() - far_processed >= FRAME {
            let mut render_ok = true;
            if self.far.len() - far_processed >= FRAME {
                let end = far_processed + FRAME;
                render_ok = self
                    .apm
                    .process_render_f32(&[&self.far[far_processed..end]], &mut [&mut self.render])
                    .is_ok();
                far_processed = end;
            }
            if self.mic.len() - mic_processed >= FRAME {
                let end = mic_processed + FRAME;
                let capture_src = &self.mic[mic_processed..end];
                let _ = self.apm.set_stream_delay_ms(40);
                if !render_ok
                    || self
                        .apm
                        .process_capture_f32(&[capture_src], &mut [&mut self.capture])
                        .is_err()
                {
                    out.extend_from_slice(capture_src);
                } else {
                    out.extend_from_slice(&self.capture);
                }
                mic_processed = end;
            }
        }
        self.mic.drain(..mic_processed);
        self.far.drain(..far_processed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Pipeline;

    fn speech(len: usize, f0: f32, seed: u32) -> Vec<f32> {
        let mut rng = seed;
        let mut phase = 0.0f32;
        (0..len)
            .map(|i| {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let t = i as f32 / RATE as f32;
                let syllable = ((t * 3.1).sin() * 0.5 + 0.5).powf(1.4);
                phase += 2.0 * std::f32::consts::PI * f0 / RATE as f32;
                let mut voiced = 0.0;
                for h in 1..=10 {
                    voiced += (phase * h as f32).sin() / h as f32;
                }
                let noise = ((rng >> 8) as f32 / 16_777_215.0) * 2.0 - 1.0;
                syllable * (0.2 * voiced + 0.05 * noise)
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn erle(mic: &[f32], out: &[f32]) -> f32 {
        20.0 * (rms(mic).max(1e-12) / rms(out).max(1e-12)).log10()
    }

    fn corr(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let mut num = 0.0;
        let mut da = 0.0;
        let mut db = 0.0;
        for i in 0..n {
            num += a[i] * b[i];
            da += a[i] * a[i];
            db += b[i] * b[i];
        }
        num / (da.sqrt() * db.sqrt()).max(1e-12)
    }

    fn best_corr(reference: &[f32], signal: &[f32]) -> f32 {
        let mut best = 0.0f32;
        for lag in 0..960 {
            if lag >= signal.len() {
                break;
            }
            let n = reference.len().min(signal.len() - lag);
            best = best.max(corr(&reference[..n], &signal[lag..lag + n]).abs());
        }
        best
    }

    fn run(aec: &mut EchoCanceller, mic: &[f32], far: Option<&[f32]>) -> Vec<f32> {
        let mut out = Vec::new();
        let mut frame = Vec::new();
        match far {
            None => {
                aec.process(mic, None, &mut frame);
                out.extend(frame);
            }
            Some(far) => {
                for (m, f) in mic.chunks(FRAME).zip(far.chunks(FRAME)) {
                    aec.process(m, Some(f), &mut frame);
                    out.extend_from_slice(&frame);
                }
            }
        }
        out
    }

    #[test]
    fn reference_ahead_of_the_microphone_does_not_shift_later_cancellation() {
        let lead = FRAME * 12;
        let len = FRAME * 400;
        let far = speech(lead + len, 140.0, 11);
        let delay = 40 * RATE as usize / 1000;
        let mut mic = vec![0.0; len];
        for i in delay..len {
            mic[i] = 0.55 * far[lead + i - delay];
        }
        let mut aec = EchoCanceller::new().unwrap();
        let mut out = Vec::new();
        aec.process(&[], Some(&far[..lead]), &mut out);
        assert!(out.is_empty());
        let mut cancelled = Vec::new();
        for (m, f) in mic.chunks(FRAME).zip(far[lead..].chunks(FRAME)) {
            aec.process(m, Some(f), &mut out);
            cancelled.extend_from_slice(&out);
        }
        let skip = RATE as usize * 2;
        let attenuation = erle(&mic[skip..], &cancelled[skip..]);
        assert!(
            attenuation > 18.0,
            "reference lead left echo attenuation at {attenuation:.2} dB"
        );
    }

    #[test]
    fn losing_reference_flushes_pending_microphone_samples_in_order() {
        let mut aec = EchoCanceller::new().unwrap();
        let before = vec![0.25; FRAME - 1];
        let after = vec![-0.125; 37];
        let mut out = Vec::new();
        aec.process(&before, Some(&before), &mut out);
        assert!(out.is_empty());
        aec.process(&after, None, &mut out);
        let expected: Vec<_> = before.into_iter().chain(after).collect();
        assert_eq!(out, expected);
        aec.process(&[0.5], None, &mut out);
        assert_eq!(out, [0.5]);
    }

    #[test]
    fn missing_or_silent_reference_keeps_the_microphone() {
        let mic = speech(FRAME * 6, 200.0, 7);
        let mut aec = EchoCanceller::new().unwrap();
        let passed = run(&mut aec, &mic, None);
        assert_eq!(passed, mic);

        let silence = vec![0.0; mic.len()];
        let mut aec = EchoCanceller::new().unwrap();
        let kept = run(&mut aec, &mic, Some(&silence));
        assert_eq!(kept.len(), mic.len());
        assert!(best_corr(&mic[FRAME * 2..], &kept[FRAME * 2..]) > 0.7);
        assert!(rms(&kept[FRAME * 2..]) > 0.5 * rms(&mic[FRAME * 2..]));
    }

    #[test]
    fn delayed_playback_bleed_is_attenuated_before_the_denoiser() {
        let len = FRAME * 400;
        let far = speech(len, 140.0, 11);
        let delay = 40 * RATE as usize / 1000;
        let mut mic = vec![0.0; len];
        for i in delay..len {
            mic[i] = 0.55 * far[i - delay];
            if i >= delay + 240 {
                mic[i] += 0.18 * far[i - delay - 240];
            }
        }
        let mut aec = EchoCanceller::new().unwrap();
        let cancelled = run(&mut aec, &mic, Some(&far));
        let skip = RATE as usize * 2;
        let cancelled_erle = erle(&mic[skip..], &cancelled[skip..]);
        assert!(
            cancelled_erle > 18.0,
            "expected echo attenuation, got {cancelled_erle:.2} dB"
        );

        let mut denoised = Vec::new();
        Pipeline::new("rnnoise", RATE)
            .unwrap()
            .push(&cancelled, true, &mut denoised)
            .unwrap();
        let mut raw = Vec::new();
        Pipeline::new("rnnoise", RATE)
            .unwrap()
            .push(&mic, true, &mut raw)
            .unwrap();
        let raw_skip = skip.min(raw.len());
        let den_skip = skip.min(denoised.len());
        assert!(
            rms(&raw[raw_skip..]) > 3.0 * rms(&denoised[den_skip..]),
            "AEC before the denoiser should leave less residual echo than the denoiser alone"
        );
    }

    #[test]
    fn reference_leading_capture_does_not_keep_a_permanent_backlog() {
        let len = FRAME * 400;
        let lead = FRAME * 12;
        let delay = FRAME * 4;
        let far = speech(len, 140.0, 11);
        let mic: Vec<_> = (lead..len).map(|i| 0.55 * far[i - delay]).collect();
        let mut aec = EchoCanceller::new().unwrap();
        let mut frame = Vec::new();
        // Render is already playing while the microphone negotiates.
        for f in far[..lead].chunks(FRAME) {
            aec.process(&[], Some(f), &mut frame);
            assert!(frame.is_empty());
            assert!(
                aec.far.len() < FRAME,
                "complete render frames must be submitted without capture"
            );
        }
        let mut out = Vec::new();
        for (m, f) in mic.chunks(FRAME).zip(far[lead..].chunks(FRAME)) {
            aec.process(m, Some(f), &mut frame);
            out.extend_from_slice(&frame);
        }
        assert_eq!(out.len(), mic.len());
        let skip = RATE as usize * 2;
        let attenuation = erle(&mic[skip..], &out[skip..]);
        assert!(
            attenuation > 18.0,
            "leading render ERLE: {attenuation:.2} dB"
        );
    }

    #[test]
    fn incomplete_render_is_retained_without_stalling_capture() {
        let mut aec = EchoCanceller::new().unwrap();
        let mic = speech(FRAME * 4, 200.0, 7);
        let far = speech(FRAME, 140.0, 11);
        let mut frame = Vec::new();
        aec.process(&mic[..FRAME], Some(&far[..FRAME - 1]), &mut frame);
        assert_eq!(frame.len(), FRAME);
        assert_eq!(aec.far, &far[..FRAME - 1]);
        aec.process(&[], Some(&far[FRAME - 1..]), &mut frame);
        assert!(frame.is_empty());
        assert!(aec.far.is_empty());
        aec.process(&mic[FRAME..], Some(&[]), &mut frame);
        assert_eq!(frame.len(), mic.len() - FRAME);
        assert!(frame.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn large_aligned_batches_keep_matching_reference_samples() {
        let len = 8192;
        let far = speech(len, 140.0, 11);
        let delay = 40 * RATE as usize / 1000;
        let mut mic = vec![0.0; len];
        for i in delay..len {
            mic[i] = 0.55 * far[i - delay];
        }
        let mut batched = EchoCanceller::new().unwrap();
        let mut framed = EchoCanceller::new().unwrap();
        let mut batch_out = Vec::new();
        let mut frame_out = Vec::new();
        let mut frame = Vec::new();
        batched.process(&mic, Some(&far), &mut batch_out);
        for (m, f) in mic.chunks(FRAME).zip(far.chunks(FRAME)) {
            framed.process(m, Some(f), &mut frame);
            frame_out.extend_from_slice(&frame);
        }
        let n = batch_out.len().min(frame_out.len());
        assert!(n >= FRAME * 16);
        assert_eq!(&batch_out[..n], &frame_out[..n]);
        let skip = FRAME * 8;
        assert!(erle(&mic[skip..n], &batch_out[skip..n]) > 12.0);
    }

    #[test]
    fn near_end_speech_survives_double_talk() {
        let len = FRAME * 400;
        let far = speech(len, 130.0, 3);
        let near = speech(len, 220.0, 9);
        let delay = 30 * RATE as usize / 1000;
        let mut mic = near.clone();
        for i in delay..len {
            mic[i] = (mic[i] + 0.45 * far[i - delay]).clamp(-1.0, 1.0);
        }
        let mut aec = EchoCanceller::new().unwrap();
        let out = run(&mut aec, &mic, Some(&far));
        let skip = RATE as usize * 2;
        let correlation = best_corr(&near[skip..], &out[skip..]);
        assert!(
            correlation > 0.45,
            "near-end correlation {correlation:.3} is too low"
        );
        assert!(rms(&out[skip..]) > 0.25 * rms(&near[skip..]));
    }
}
