//! Encoder for one profile and a decoder for any media mode.

use samband_proto::media::{self as modes, Framing};

use crate::codec2::Codec2;
use crate::profile::{Codec, Profile};
use crate::resample::{Decimator, Interpolator};
use crate::{CHUNK, Error, Result, SAMPLE_RATE};

/// 48 kHz to Codec2's 8 kHz.
const C2_RATIO: usize = 6;
/// Longest Opus packet the protocol allows, in samples.
const OPUS_MAX_SAMPLES: usize = CHUNK * 6;

pub struct Encoder {
    inner: Enc,
}

enum Enc {
    Codec2 { codec: Codec2, down: Decimator },
    Opus { enc: opus::Encoder },
}

impl Encoder {
    pub fn new(profile: &Profile) -> Result<Self> {
        let inner = match profile.codec {
            Codec::Codec2 { bitrate } => {
                Enc::Codec2 { codec: Codec2::new(bitrate)?, down: Decimator::new(C2_RATIO) }
            }
            Codec::Opus { bitrate, wideband } => {
                let mut enc =
                    opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip)?;
                enc.set_bitrate(opus::Bitrate::Bits(bitrate as i32))?;
                // Constant bitrate: packet sizes must not depend on the speech.
                enc.set_vbr(false)?;
                enc.set_bandwidth(if wideband {
                    opus::Bandwidth::Wideband
                } else {
                    opus::Bandwidth::Narrowband
                })?;
                enc.set_signal(opus::Signal::Voice)?;
                Enc::Opus { enc }
            }
        };
        Ok(Encoder { inner })
    }

    /// Length of one codec frame in 20 ms units. Audio handed to
    /// [`encode`](Self::encode) must be a whole number of frames.
    pub fn frame_units(&self) -> usize {
        match &self.inner {
            Enc::Codec2 { codec, .. } => codec.samples_per_frame() * C2_RATIO / CHUNK,
            Enc::Opus { .. } => 1,
        }
    }

    /// Encode audio (normally `profile.packet_units() * CHUNK` samples, less
    /// for the last packet of a burst) into the `frames` field of a media
    /// record.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>> {
        match &mut self.inner {
            Enc::Codec2 { codec, down } => {
                let low = down.process(pcm);
                let frames: Vec<Vec<u8>> =
                    low.chunks_exact(codec.samples_per_frame()).map(|f| codec.encode(f)).collect();
                Ok(modes::pack_frames(codec.bits_per_frame(), &frames))
            }
            Enc::Opus { enc } => Ok(enc.encode_vec(pcm, 1500)?),
        }
    }
}

fn codec2_bitrate(mode: u8) -> Option<u32> {
    Some(match mode {
        modes::C2_3200 => 3200,
        modes::C2_2400 => 2400,
        modes::C2_1600 => 1600,
        modes::C2_1400 => 1400,
        modes::C2_1300 => 1300,
        modes::C2_1200 => 1200,
        modes::C2_700C => 700,
        _ => return None,
    })
}

/// Decodes whatever mode each packet uses and fills gaps.
pub struct Decoder {
    codec2: Vec<(u8, Codec2)>,
    up: Interpolator,
    opus: Option<opus::Decoder>,
    last_was_opus: bool,
    /// Last 20 ms of output, for concealment.
    tail: Vec<i16>,
    concealed_in_a_row: u32,
}

impl Decoder {
    pub fn new() -> Self {
        Decoder {
            codec2: Vec::new(),
            up: Interpolator::new(C2_RATIO),
            opus: None,
            last_was_opus: false,
            tail: vec![0; CHUNK],
            concealed_in_a_row: 0,
        }
    }

    /// Media modes this decoder accepts, as a handshake MODES bitmap.
    pub fn supported_modes() -> u32 {
        modes::bitmap(&modes::MODES.iter().map(|m| m.id).collect::<Vec<_>>())
    }

    /// Decode the `frames` field of a media record to 48 kHz audio. The
    /// result is a whole number of 20 ms chunks.
    pub fn decode(&mut self, mode: u8, frames: &[u8]) -> Result<Vec<i16>> {
        let info = modes::mode(mode).ok_or(Error::Mode(mode))?;
        let pcm = match info.framing {
            Framing::FixedBits(bits) => {
                let idx = match self.codec2.iter().position(|(m, _)| *m == mode) {
                    Some(i) => i,
                    None => {
                        let bitrate = codec2_bitrate(mode).ok_or(Error::Mode(mode))?;
                        self.codec2.push((mode, Codec2::new(bitrate)?));
                        self.codec2.len() - 1
                    }
                };
                let codec = &mut self.codec2[idx].1;
                let low: Vec<i16> = modes::unpack_frames(bits, frames)
                    .iter()
                    .flat_map(|f| codec.decode(f))
                    .collect();
                if low.is_empty() {
                    return Err(Error::Payload);
                }
                self.last_was_opus = false;
                self.up.process(&low)
            }
            Framing::OpusPacket => {
                let dec = match &mut self.opus {
                    Some(d) => d,
                    slot => slot.insert(opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono)?),
                };
                let samples = dec.get_nb_samples(frames)?;
                if samples == 0 || samples % CHUNK != 0 || samples > OPUS_MAX_SAMPLES {
                    return Err(Error::Payload);
                }
                let mut pcm = vec![0i16; samples];
                dec.decode(frames, &mut pcm, false)?;
                self.last_was_opus = true;
                pcm
            }
        };
        self.tail.copy_from_slice(&pcm[pcm.len() - CHUNK..]);
        self.concealed_in_a_row = 0;
        Ok(pcm)
    }

    /// Produce 20 ms of audio for a gap: Opus's own loss concealment, or for
    /// Codec2 the last 20 ms repeated at rapidly decreasing level.
    pub fn conceal(&mut self) -> Vec<i16> {
        self.concealed_in_a_row += 1;
        if self.last_was_opus
            && let Some(dec) = &mut self.opus
        {
            let mut pcm = vec![0i16; CHUNK];
            if dec.decode(&[], &mut pcm, false).is_ok() {
                return pcm;
            }
        }
        if self.concealed_in_a_row > 4 {
            return vec![0; CHUNK];
        }
        let gain = 0.5f32.powi(self.concealed_in_a_row as i32);
        self.tail.iter().map(|&s| (f32::from(s) * gain) as i16).collect()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}
