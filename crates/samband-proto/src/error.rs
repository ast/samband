use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum Error {
    #[error("packet too short")]
    Truncated,
    #[error("unexpected packet type {0:#x}")]
    PacketType(u8),
    #[error("reserved flag bits set")]
    ReservedFlags,
    #[error("unsupported protocol version {0}")]
    Version(u8),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("pre-shared key required for peer handshakes and forbidden for relay handshakes")]
    Psk,
    #[error("authentication failed")]
    Auth,
    #[error("replayed or too old packet")]
    Replay,
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("unknown critical extension {0:#x}")]
    CriticalExtension(u8),
    #[error("send counter exhausted, rekey required")]
    CounterExhausted,
    #[error("{0} does not fit its field")]
    TooLarge(&'static str),
}

impl From<snow::Error> for Error {
    fn from(e: snow::Error) -> Self {
        Error::Handshake(e.to_string())
    }
}
