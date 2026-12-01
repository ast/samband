//! Media modes and frame layout inside a media record (PROTOCOL.md section 7).

/// How the frames of a mode are laid out in a media record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// Fixed-size frames of this many bits, packed back to back, most
    /// significant bit first, zero-padded to a whole byte at the end.
    FixedBits(usize),
    /// Exactly one Opus packet (RFC 6716), which describes its own bandwidth,
    /// frame count and duration.
    OpusPacket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub id: u8,
    pub name: &'static str,
    pub framing: Framing,
    /// Duration of one frame in milliseconds; `None` when the payload says.
    pub frame_ms: Option<u16>,
}

pub const C2_3200: u8 = 1;
pub const C2_2400: u8 = 2;
pub const C2_1600: u8 = 3;
pub const C2_1400: u8 = 4;
pub const C2_1300: u8 = 5;
pub const C2_1200: u8 = 6;
pub const C2_700C: u8 = 7;
pub const OPUS: u8 = 16;

pub const MODES: &[Mode] = &[
    codec2(C2_3200, "Codec2 3200", 64, 20),
    codec2(C2_2400, "Codec2 2400", 48, 20),
    codec2(C2_1600, "Codec2 1600", 64, 40),
    codec2(C2_1400, "Codec2 1400", 56, 40),
    codec2(C2_1300, "Codec2 1300", 52, 40),
    codec2(C2_1200, "Codec2 1200", 48, 40),
    codec2(C2_700C, "Codec2 700C", 28, 40),
    Mode { id: OPUS, name: "Opus", framing: Framing::OpusPacket, frame_ms: None },
];

const fn codec2(id: u8, name: &'static str, bits: usize, ms: u16) -> Mode {
    Mode { id, name, framing: Framing::FixedBits(bits), frame_ms: Some(ms) }
}

pub fn mode(id: u8) -> Option<&'static Mode> {
    MODES.iter().find(|m| m.id == id)
}

/// Capability bitmap (handshake extension MODES) with every mode in `ids`.
pub fn bitmap(ids: &[u8]) -> u32 {
    ids.iter().fold(0, |acc, id| acc | 1 << id)
}

/// Pack fixed-size frames back to back. Each input frame holds `bits` bits
/// MSB-first in `ceil(bits / 8)` bytes, which is how libcodec2 emits them.
///
/// # Panics
/// If a frame is shorter than `ceil(bits / 8)` bytes.
pub fn pack_frames<F: AsRef<[u8]>>(bits: usize, frames: &[F]) -> Vec<u8> {
    let mut out = vec![0u8; (bits * frames.len()).div_ceil(8)];
    let mut pos = 0;
    for frame in frames {
        let frame = frame.as_ref();
        for i in 0..bits {
            if frame[i / 8] & (0x80 >> (i % 8)) != 0 {
                out[pos / 8] |= 0x80 >> (pos % 8);
            }
            pos += 1;
        }
    }
    out
}

/// Inverse of [`pack_frames`]. The frame count is `floor(8 * len / bits)`;
/// each returned frame is `ceil(bits / 8)` bytes with zero padding bits.
pub fn unpack_frames(bits: usize, data: &[u8]) -> Vec<Vec<u8>> {
    let count = data.len() * 8 / bits;
    (0..count)
        .map(|n| {
            let mut frame = vec![0u8; bits.div_ceil(8)];
            for i in 0..bits {
                let pos = n * bits + i;
                if data[pos / 8] & (0x80 >> (pos % 8)) != 0 {
                    frame[i / 8] |= 0x80 >> (i % 8);
                }
            }
            frame
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_round_trips_for_every_fixed_mode() {
        for m in MODES {
            let Framing::FixedBits(bits) = m.framing else { continue };
            for count in 1..=12usize {
                let frames: Vec<Vec<u8>> = (0..count)
                    .map(|n| {
                        let mut f: Vec<u8> =
                            (0..bits.div_ceil(8)).map(|i| (n * 37 + i * 101 + 0x5a) as u8).collect();
                        // Padding bits of a frame are zero.
                        if bits % 8 != 0 {
                            *f.last_mut().unwrap() &= 0xff << (8 - bits % 8);
                        }
                        f
                    })
                    .collect();
                let packed = pack_frames(bits, &frames);
                assert_eq!(packed.len(), (bits * count).div_ceil(8));
                assert_eq!(unpack_frames(bits, &packed), frames, "{} x{count}", m.name);
            }
        }
    }

    #[test]
    fn ten_700c_frames_are_35_bytes() {
        assert_eq!(pack_frames(28, &[[0xffu8, 0xff, 0xff, 0xf0]; 10]), vec![0xff; 35]);
    }

    #[test]
    fn ids_are_unique_and_fit_the_record_field() {
        for (i, m) in MODES.iter().enumerate() {
            assert!(m.id <= 0x3f);
            assert!(MODES[i + 1..].iter().all(|o| o.id != m.id));
        }
    }
}
