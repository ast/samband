//! Platform-neutral call engine: owns the socket, the session, the codecs and
//! the timers. Front ends give it audio through the [`audio`] traits, send
//! [`Command`]s and render the [`Event`]s it emits.

pub mod audio;
mod call;
mod stats;

pub use call::{CallConfig, Command, EndReason, Event, Role, Route, run};
pub use samband_media::{PROFILES, PlayoutStats, Profile};
pub use samband_proto::{Identity, Report};
pub use stats::{PacketMark, Stats};
