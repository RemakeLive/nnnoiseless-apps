use crate::{Error, STREAM_RATE};
use std::sync::Arc;

/// Number of columns in an [`Overview`].
pub const OVERVIEW_COLUMNS: usize = 400;

/// Planar audio normalized to `-1.0..=1.0`. Cloning is cheap.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    rate: u32,
    channels: Arc<[Vec<f32>]>,
}

impl Audio {
    /// Bound both decoded and resampled audio before allocating either buffer.
    /// Processing can hold several copies, including all channels for linked RNNoise.
    pub fn validate_size(rate: u32, frames: usize, channels: usize) -> Result<(), Error> {
        const MAX_SAMPLES: usize = 256 * 1024 * 1024 / size_of::<f32>();
        if !(8_000..=384_000).contains(&rate) {
            return Err(Error::Invalid(format!(
                "Unsupported sample rate {rate} Hz (expected 8000–384000 Hz)"
            )));
        }
        if frames == 0 || channels == 0 {
            return Err(Error::Invalid("the audio is empty".into()));
        }
        let projected = (frames as u128 * STREAM_RATE as u128).div_ceil(rate as u128);
        if projected.max(frames as u128) > (MAX_SAMPLES / channels) as u128 {
            return Err(Error::Invalid(
                "Audio exceeds 256 MiB when decoded or resampled to 48 kHz".into(),
            ));
        }
        Ok(())
    }

    /// Every channel must have the same, non-zero length.
    pub fn new(rate: u32, channels: Vec<Vec<f32>>) -> Result<Self, Error> {
        let frames = channels.first().map_or(0, Vec::len);
        Self::validate_size(rate, frames, channels.len())?;
        if channels.iter().any(|c| c.len() != frames) {
            return Err(Error::Invalid("the audio is empty or malformed".into()));
        }
        Ok(Self {
            rate,
            channels: channels.into(),
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> &[Vec<f32>] {
        &self.channels
    }

    pub fn frames(&self) -> usize {
        self.channels[0].len()
    }

    pub fn seconds(&self) -> f32 {
        self.frames() as f32 / self.rate as f32
    }

    /// Scales every sample. Unity gain shares the existing buffers.
    pub fn with_gain_db(&self, db: f32) -> Self {
        if db == 0.0 {
            return self.clone();
        }
        let gain = 10f32.powf(db / 20.0);
        self.map_channels(|c| c.iter().map(|s| s * gain).collect())
    }

    pub(crate) fn map_channels(&self, f: impl Fn(&[f32]) -> Vec<f32>) -> Self {
        Self {
            rate: self.rate,
            channels: self.channels.iter().map(|c| f(c)).collect(),
        }
    }
}

/// A fixed-size summary for drawing, taken across all channels.
#[derive(Clone, Debug, PartialEq)]
pub struct Overview {
    pub peaks: Vec<f32>,
    pub rms: Vec<f32>,
    /// Position of the loudest column, in `0.0..=1.0`.
    pub loudest: f32,
    /// Peak of the first two channels in dBFS. Mono is reported on both.
    pub peak_db: [f32; 2],
}

impl Overview {
    /// Silence, ready for [`Overview::push`].
    pub fn silent() -> Self {
        Self {
            peaks: vec![0.0; OVERVIEW_COLUMNS],
            rms: vec![0.0; OVERVIEW_COLUMNS],
            loudest: 0.0,
            peak_db: [f32::NEG_INFINITY; 2],
        }
    }

    /// Scrolls a new column in from the right. The level falls back gradually.
    pub fn push(&mut self, peak: f32, rms: f32) {
        const FALL_DB: f32 = 1.0;
        self.peaks.rotate_left(1);
        self.rms.rotate_left(1);
        self.peaks[OVERVIEW_COLUMNS - 1] = peak;
        self.rms[OVERVIEW_COLUMNS - 1] = rms;
        let level = (20.0 * peak.log10()).max(self.peak_db[0] - FALL_DB);
        self.peak_db = [level; 2];
    }

    pub fn new(audio: &Audio) -> Self {
        let frames = audio.frames();
        let (mut peaks, mut rms) = (Vec::new(), Vec::new());
        for i in 0..OVERVIEW_COLUMNS {
            let start = i * frames / OVERVIEW_COLUMNS;
            let end = ((i + 1) * frames / OVERVIEW_COLUMNS).max(start + 1);
            let (mut peak, mut energy) = (0f32, 0f64);
            for channel in audio.channels() {
                for &s in &channel[start..end] {
                    peak = peak.max(s.abs());
                    energy += (s * s) as f64;
                }
            }
            let count = (end - start) * audio.channels().len();
            peaks.push(peak);
            rms.push((energy / count as f64).sqrt() as f32);
        }
        let mut loudest = 0;
        for (i, &p) in peaks.iter().enumerate() {
            if p > peaks[loudest] {
                loudest = i;
            }
        }
        let db = |c: &Vec<f32>| 20.0 * c.iter().fold(0f32, |m, s| m.max(s.abs())).log10();
        let channels = audio.channels();
        let left = db(&channels[0]);
        Self {
            peaks,
            rms,
            loudest: loudest as f32 / (OVERVIEW_COLUMNS - 1) as f32,
            peak_db: [left, channels.get(1).map_or(left, db)],
        }
    }
}

/// Audio together with its precomputed summary.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub audio: Audio,
    pub overview: Overview,
}

impl Track {
    pub fn new(audio: Audio) -> Self {
        let overview = Overview::new(&audio);
        Self { audio, overview }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_audio_is_rejected() {
        assert!(Audio::new(48_000, vec![]).is_err());
        assert!(Audio::new(48_000, vec![vec![]]).is_err());
        assert!(Audio::new(0, vec![vec![0.0]]).is_err());
        assert!(Audio::new(48_000, vec![vec![0.0; 2], vec![0.0; 3]]).is_err());
    }

    #[test]
    fn limits_rates_and_total_resampled_size_across_channels() {
        for rate in [1, 7_999, 384_001, u32::MAX] {
            assert!(Audio::new(rate, vec![vec![0.0]]).is_err());
        }
        for rate in [8_000, 384_000] {
            assert!(Audio::new(rate, vec![vec![0.0]]).is_ok());
        }
        assert!(Audio::validate_size(8_000, 6_000_000, 1).is_ok());
        assert!(Audio::validate_size(8_000, 6_000_000, 2).is_err());
        assert!(Audio::validate_size(384_000, usize::MAX, 2).is_err());
    }

    #[test]
    fn overview_finds_the_loudest_column_and_handles_short_clips() {
        let mut samples = vec![0.1; 4_000];
        samples[3_999] = -0.5;
        let o = Overview::new(&Audio::new(48_000, vec![samples]).unwrap());
        assert_eq!(o.peaks.len(), OVERVIEW_COLUMNS);
        assert_eq!(o.loudest, 1.0);
        assert!((o.peak_db[1] + 6.02).abs() < 0.01);

        let short = Overview::new(&Audio::new(48_000, vec![vec![0.5; 3]]).unwrap());
        assert!(short.peaks.iter().all(|&p| p == 0.5));
    }
}
