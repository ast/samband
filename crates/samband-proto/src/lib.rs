//! Sans-IO implementation of the Samband wire protocol.
//!
//! The normative description is `docs/PROTOCOL.md`; section numbers in the
//! module docs refer to it. Nothing here touches sockets, clocks or audio:
//! callers pass bytes and timestamps in and get bytes out, which keeps the
//! crate portable and fuzzable.

pub mod address;
pub mod base32;
pub mod error;
pub mod handshake;
pub mod media;
pub mod record;
pub mod replay;
pub mod selftest;
pub mod session;
pub mod totp;
pub mod wire;

pub use error::Error;
pub use handshake::{Extensions, Flavor, Identity, InitHello, Initiator, RespHello, Responder};
pub use record::{Call, CallOp, Media, Record, Report};
pub use session::{Opened, Session};

pub type Result<T> = std::result::Result<T, Error>;

/// Protocol version carried in handshake payloads.
pub const VERSION: u8 = 1;

/// Default UDP port of a relay (the 1000th prime).
pub const RELAY_PORT: u16 = 7919;
/// Default UDP port of a client's direct listener (the 1001st prime).
pub const DIRECT_PORT: u16 = 7927;
