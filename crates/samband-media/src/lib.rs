//! Audio side of Samband: codecs, bitrate profiles, packetisation and the
//! playout (jitter) buffer.
//!
//! Everything outside this crate handles audio as 48 kHz mono `i16` in
//! 20 ms chunks ([`CHUNK`] samples), which is also the unit of the protocol's
//! media timestamp.

pub mod codec;
mod codec2;
pub mod packetizer;
pub mod playout;
pub mod profile;
pub mod rate;
pub mod resample;

pub use packetizer::Packetizer;
pub use playout::{Playout, PlayoutStats};
pub use profile::{PROFILES, Profile};
pub use rate::RateController;

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms chunk.
pub const CHUNK: usize = 960;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unsupported media mode {0}")]
    Mode(u8),
    #[error("codec2: {0}")]
    Codec2(&'static str),
    #[error("opus: {0}")]
    Opus(#[from] opus::Error),
    #[error("malformed media payload")]
    Payload,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Start-up check of both codecs: every profile must encode to the size the
/// protocol expects and decode back to the same amount of audio.
pub fn selftest() -> Vec<(&'static str, bool)> {
    PROFILES
        .iter()
        .map(|profile| {
            let run = || -> Result<bool> {
                let mut packetizer = Packetizer::new(profile)?;
                let mut decoder = codec::Decoder::new();
                let chunk: Vec<i16> = (0..CHUNK).map(|i| ((i * 37 % 200) as i16 - 100) * 50).collect();
                for _ in 0..profile.packet_units() - 1 {
                    if packetizer.push(&chunk)?.is_some() {
                        return Ok(false);
                    }
                }
                let Some(media) = packetizer.push(&chunk)? else { return Ok(false) };
                let expected = (profile.codec_bitrate() * profile.packet_ms).div_ceil(8000) as usize;
                let pcm = decoder.decode(media.mode, &media.frames)?;
                Ok(media.frames.len() == expected && pcm.len() == profile.packet_units() * CHUNK)
            };
            (profile.name, run().unwrap_or(false))
        })
        .collect()
}
