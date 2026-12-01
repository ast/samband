//! WAV files as audio source and sink.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use samband_core::audio::{AudioSink, AudioSource, SourceRead};
use samband_media::resample::Interpolator;
use samband_media::{CHUNK, SAMPLE_RATE};

/// A whole WAV file converted to 48 kHz mono, played once.
pub struct WavSource {
    samples: Vec<i16>,
    position: usize,
}

impl WavSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut reader = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let spec = reader.spec();
        if spec.sample_format != hound::SampleFormat::Int || spec.bits_per_sample != 16 {
            return Err(format!("{}: only 16-bit PCM WAV is supported", path.display()));
        }
        if spec.sample_rate == 0 || !SAMPLE_RATE.is_multiple_of(spec.sample_rate) {
            return Err(format!(
                "{}: sample rate {} Hz is not supported (use 8000, 16000, 24000 or 48000)",
                path.display(),
                spec.sample_rate
            ));
        }
        let interleaved: Vec<i16> =
            reader.samples::<i16>().collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        let channels = usize::from(spec.channels.max(1));
        let mono: Vec<i16> = interleaved
            .chunks_exact(channels)
            .map(|frame| (frame.iter().map(|&s| i32::from(s)).sum::<i32>() / channels as i32) as i16)
            .collect();
        let factor = (SAMPLE_RATE / spec.sample_rate) as usize;
        Ok(WavSource { samples: Interpolator::new(factor).process(&mono), position: 0 })
    }

    pub fn seconds(&self) -> f32 {
        self.samples.len() as f32 / SAMPLE_RATE as f32
    }
}

impl AudioSource for WavSource {
    fn read(&mut self, chunk: &mut [i16]) -> SourceRead {
        let rest = &self.samples[self.position..];
        if rest.is_empty() {
            return SourceRead::End;
        }
        let n = rest.len().min(CHUNK);
        chunk[..n].copy_from_slice(&rest[..n]);
        chunk[n..].fill(0);
        self.position += n;
        SourceRead::Chunk
    }
}

/// Writes received audio to a 48 kHz mono WAV file.
pub struct WavSink {
    writer: Option<hound::WavWriter<BufWriter<File>>>,
}

impl WavSink {
    pub fn create(path: &Path) -> Result<Self, String> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(WavSink { writer: Some(writer) })
    }
}

impl AudioSink for WavSink {
    fn write(&mut self, chunk: &[i16]) {
        if let Some(writer) = &mut self.writer {
            for &sample in chunk {
                if writer.write_sample(sample).is_err() {
                    self.writer = None;
                    eprintln!("warning: writing the output WAV failed; recording stopped");
                    return;
                }
            }
        }
    }
}

impl Drop for WavSink {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take()
            && let Err(e) = writer.finalize()
        {
            eprintln!("warning: could not finalize the output WAV: {e}");
        }
    }
}
