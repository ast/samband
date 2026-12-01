//! Outer packet layout (PROTOCOL.md section 3).

use crate::{Error, Result};

pub const TYPE_HS_INIT: u8 = 1;
pub const TYPE_HS_RESP: u8 = 2;
pub const TYPE_TRANSPORT: u8 = 3;

/// Handshake packets: type/flags byte + channel ID.
pub const HS_HEADER_LEN: usize = 3;
/// Transport packets: type/flags byte + channel ID + low 16 counter bits.
pub const HEADER_LEN: usize = 5;
pub const TAG_LEN: usize = 16;
/// Bytes a transport packet adds around its plaintext.
pub const TRANSPORT_OVERHEAD: usize = HEADER_LEN + TAG_LEN;

/// Packet type from the first byte. Fails on an empty packet or non-zero
/// reserved flag bits.
pub fn packet_type(packet: &[u8]) -> Result<u8> {
    let b = *packet.first().ok_or(Error::Truncated)?;
    if b & 0x0f != 0 {
        return Err(Error::ReservedFlags);
    }
    Ok(b >> 4)
}

/// Receiver channel ID (bytes 1-2), used for demultiplexing before any
/// cryptographic processing.
pub fn channel(packet: &[u8]) -> Result<u16> {
    match packet {
        [_, hi, lo, ..] => Ok(u16::from_be_bytes([*hi, *lo])),
        _ => Err(Error::Truncated),
    }
}

/// Rewrite the channel ID in place. This is all a relay does to a forwarded
/// packet; the field is not authenticated.
pub fn set_channel(packet: &mut [u8], channel: u16) -> Result<()> {
    let field = packet.get_mut(1..3).ok_or(Error::Truncated)?;
    field.copy_from_slice(&channel.to_be_bytes());
    Ok(())
}

pub(crate) fn expect_type(packet: &[u8], wanted: u8) -> Result<()> {
    let t = packet_type(packet)?;
    if t == wanted { Ok(()) } else { Err(Error::PacketType(t)) }
}
