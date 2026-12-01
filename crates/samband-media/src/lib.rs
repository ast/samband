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
pub mod resample;

pub use packetizer::Packetizer;
pub use playout::{Playout, PlayoutStats};
pub use profile::{PROFILES, Profile};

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
