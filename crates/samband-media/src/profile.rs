//! Bitrate profiles: a codec setting plus how much audio goes in one packet.

use samband_proto::media as modes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// Codec2 at this nominal bitrate.
    Codec2 { bitrate: u32 },
    /// Opus, constant bitrate, narrowband (4 kHz) or wideband (8 kHz) audio.
    Opus { bitrate: u32, wideband: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    /// Protocol media mode ID.
    pub mode: u8,
    pub codec: Codec,
    /// Audio per packet in milliseconds (a multiple of 20).
    pub packet_ms: u32,
}

impl Profile {
    /// Audio per packet in 20 ms units.
    pub fn packet_units(&self) -> usize {
        (self.packet_ms / 20) as usize
    }

    pub fn codec_bitrate(&self) -> u32 {
        match self.codec {
            Codec::Codec2 { bitrate } | Codec::Opus { bitrate, .. } => bitrate,
        }
    }

    /// Nominal bit rate on the wire over IPv4/UDP, all overhead included
    /// (PROTOCOL.md section 7.1).
    pub fn wire_bitrate(&self) -> u32 {
        let payload = (self.codec_bitrate() * self.packet_ms).div_ceil(8000);
        (53 + payload) * 8 * 1000 / self.packet_ms
    }

    pub fn by_name(name: &str) -> Option<&'static Profile> {
        PROFILES.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }
}

/// The profile ladder, narrowest first.
pub const PROFILES: &[Profile] = &[
    Profile { name: "p0", mode: modes::C2_700C, codec: Codec::Codec2 { bitrate: 700 }, packet_ms: 400 },
    Profile { name: "p1", mode: modes::C2_1300, codec: Codec::Codec2 { bitrate: 1300 }, packet_ms: 400 },
    Profile { name: "p2", mode: modes::C2_3200, codec: Codec::Codec2 { bitrate: 3200 }, packet_ms: 160 },
    Profile {
        name: "p3",
        mode: modes::OPUS,
        codec: Codec::Opus { bitrate: 6000, wideband: false },
        packet_ms: 120,
    },
    Profile {
        name: "p4",
        mode: modes::OPUS,
        codec: Codec::Opus { bitrate: 12_000, wideband: true },
        packet_ms: 120,
    },
    Profile {
        name: "p5",
        mode: modes::OPUS,
        codec: Codec::Opus { bitrate: 24_000, wideband: true },
        packet_ms: 40,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_rates_match_the_spec_table() {
        let rates: Vec<u32> = PROFILES.iter().map(Profile::wire_bitrate).collect();
        assert_eq!(rates, [1760, 2360, 5850, 9533, 15_533, 34_600]);
    }
}
