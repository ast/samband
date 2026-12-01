//! Platform-neutral call engine: owns the socket, the session, the codecs and
//! the timers. Front ends give it audio through the [`audio`] traits, send
//! [`Command`]s and render the [`Event`]s it emits.

pub mod audio;
mod call;
mod stats;

pub use call::{CallConfig, CallIn, Command, EndReason, Event, Peer, Rate, Role, Route, run};
pub use samband_media::{PROFILES, PlayoutStats, Profile};
pub use samband_proto::{Identity, Report};
pub use stats::{PacketMark, Stats};

/// One line of the start-up self-test.
pub struct SelfTestLine {
    pub name: String,
    pub passed: bool,
}

/// Known-answer tests for the cryptography and a round trip through every
/// codec profile. A front end must not place or answer calls if any fails.
pub fn selftest() -> Vec<SelfTestLine> {
    let crypto = samband_proto::selftest::run()
        .into_iter()
        .map(|c| SelfTestLine { name: c.name.to_string(), passed: c.passed });
    let codecs = samband_media::selftest()
        .into_iter()
        .map(|(name, passed)| SelfTestLine { name: format!("codec profile {name}"), passed });
    crypto.chain(codecs).collect()
}
