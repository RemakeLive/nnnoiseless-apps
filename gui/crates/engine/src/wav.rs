use gui_core::{Audio, AudioStore, Error};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::{
    io::{Read, Write},
    path::Path,
};

/// Reads integer and 32-bit float WAV files, and writes 16-bit PCM.
pub struct WavStore;

fn error(path: &Path, e: hound::Error) -> Error {
    Error::Io(format!("{}: {e}", path.display()))
}

/// WavReader::spec exposes valid bits only. Sample::read also gets the
/// container size, so we can reject 24-in-32 before hound reads the low
/// 24 bits of what may be left-aligned extensible PCM.
struct PackedPcm(i32);

impl hound::Sample for PackedPcm {
    fn read<R: Read>(
        reader: &mut R,
        format: SampleFormat,
        bytes: u16,
        bits: u16,
    ) -> hound::Result<Self> {
        if bytes != bits / 8 {
            return Err(hound::Error::FormatError(
                "padded PCM (including 24-bit in 32-bit containers) is unsupported. Export a packed PCM WAV",
            ));
        }
        i32::read(reader, format, bytes, bits).map(Self)
    }

    fn write<W: Write>(self, writer: &mut W, bits: u16) -> hound::Result<()> {
        self.0.write(writer, bits)
    }

    fn write_padded<W: Write>(self, writer: &mut W, bits: u16, bytes: u16) -> hound::Result<()> {
        self.0.write_padded(writer, bits, bytes)
    }

    fn as_i16(self) -> i16 {
        self.0.as_i16()
    }
}

impl AudioStore for WavStore {
    fn load(&self, path: &Path) -> Result<Audio, Error> {
        let fail = |e| error(path, e);
        let mut reader = WavReader::open(path).map_err(fail)?;
        let spec = reader.spec();
        Audio::validate_size(
            spec.sample_rate,
            reader.duration() as usize,
            spec.channels as usize,
        )?;
        let samples: Vec<f32> = match spec.sample_format {
            SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>(),
            SampleFormat::Int => {
                if !matches!(spec.bits_per_sample, 8 | 16 | 24 | 32) {
                    return Err(Error::Invalid(format!(
                        "Unsupported {}-bit integer WAV. Use 8, 16, 24 or 32-bit packed PCM",
                        spec.bits_per_sample
                    )));
                }
                let scale = (1u64 << (spec.bits_per_sample - 1)) as f32;
                reader
                    .samples::<PackedPcm>()
                    .map(|s| s.map(|PackedPcm(s)| s as f32 / scale))
                    .collect()
            }
        }
        .map_err(fail)?;
        if samples.iter().any(|s| !s.is_finite()) {
            return Err(Error::Invalid("the WAV contains non-finite samples".into()));
        }
        let count = spec.channels as usize;
        let channels = (0..count)
            .map(|c| samples.iter().skip(c).step_by(count).copied().collect())
            .collect();
        Audio::new(spec.sample_rate, channels)
    }

    fn save(&self, path: &Path, audio: &Audio) -> Result<(), Error> {
        let fail = |e| error(path, e);
        let channels = u16::try_from(audio.channels().len())
            .map_err(|_| Error::Invalid("too many channels".into()))?;
        let spec = WavSpec {
            channels,
            sample_rate: audio.rate(),
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        // Never truncate an existing recording until the replacement has finalized.
        let io_error = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
        {
            let mut writer =
                WavWriter::new(std::io::BufWriter::new(temp.as_file_mut()), spec).map_err(fail)?;
            for i in 0..audio.frames() {
                for channel in audio.channels() {
                    // Float to integer casts saturate, which clips overloads.
                    let sample = (channel[i] * 32_768.0).round() as i16;
                    writer.write_sample(sample).map_err(fail)?;
                }
            }
            writer.finalize().map_err(fail)?;
        }
        temp.as_file().sync_all().map_err(io_error)?;
        temp.persist(path).map_err(|e| io_error(e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_extreme_wav_rates() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let spec = WavSpec {
            channels: 1,
            sample_rate: 1,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut writer = WavWriter::create(file.path(), spec).unwrap();
        writer.write_sample(1i16).unwrap();
        writer.finalize().unwrap();
        let err = WavStore.load(file.path()).unwrap_err();
        assert!(err.to_string().contains("sample rate"));
    }

    #[test]
    fn extensible_pcm_requires_supported_valid_bits_and_packed_samples() {
        use std::io::{Seek, SeekFrom};
        for bytes_per_sample in [3, 4] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            let spec = WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 24,
                sample_format: SampleFormat::Int,
            };
            let mut writer = WavWriter::new_with_spec_ex(
                file.as_file_mut(),
                hound::WavSpecEx {
                    spec,
                    bytes_per_sample,
                },
            )
            .unwrap();
            writer.write_sample(1i32 << 22).unwrap();
            writer.finalize().unwrap();
            let loaded = WavStore.load(file.path());
            if bytes_per_sample == 3 {
                assert_eq!(loaded.unwrap().channels()[0], [0.5]);
            } else {
                assert!(loaded.unwrap_err().to_string().contains("padded PCM"));
            }

            // wValidBitsPerSample in hound's WAVEFORMATEXTENSIBLE header.
            file.seek(SeekFrom::Start(38)).unwrap();
            file.write_all(&20u16.to_le_bytes()).unwrap();
            let err = WavStore.load(file.path()).unwrap_err();
            assert!(err.to_string().contains("20-bit"));
        }
    }

    #[test]
    fn stereo_round_trip_clips_overloads() {
        let path = std::env::temp_dir().join(format!("nnnoiseless-gui-{}.wav", std::process::id()));
        let audio = Audio::new(44_100, vec![vec![0.5, -0.25], vec![2.0, -2.0]]).unwrap();
        WavStore.save(&path, &audio).unwrap();
        let back = WavStore.load(&path);
        std::fs::remove_file(&path).unwrap();
        let back = back.unwrap();
        assert_eq!(back.rate(), 44_100);
        assert_eq!(back.channels()[0], [0.5, -0.25]);
        assert_eq!(back.channels()[1], [32_767.0 / 32_768.0, -1.0]);
    }

    #[test]
    fn save_replaces_a_completed_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("take.wav");
        let original = Audio::new(48_000, vec![vec![0.25; 32]]).unwrap();
        WavStore.save(&path, &original).unwrap();
        let replacement = Audio::new(48_000, vec![vec![0.5; 64]]).unwrap();
        WavStore.save(&path, &replacement).unwrap();
        assert_eq!(WavStore.load(&path).unwrap(), replacement);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn missing_files_report_their_path() {
        let e = WavStore.load(Path::new("/nope/a.wav")).unwrap_err();
        assert!(e.to_string().contains("/nope/a.wav"));
    }
}
