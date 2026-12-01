//! Records carried inside transport packets (PROTOCOL.md section 6).
//!
//! The plaintext of a transport packet is a sequence of records. Each starts
//! with a kind byte. If bit 7 of that byte is set the body runs to the end of
//! the plaintext; otherwise a one-byte length follows.

use crate::{Error, Result};

const FINAL: u8 = 0x80;

const KIND_PAD: u8 = 0;
const KIND_MEDIA: u8 = 1;
const KIND_REPORT: u8 = 2;
const KIND_CALL: u8 = 3;
const KIND_PING: u8 = 4;
const KIND_PONG: u8 = 5;
const KIND_ACK: u8 = 6;
const KIND_CONNECT: u8 = 16;
const KIND_CONNECTED: u8 = 17;
const KIND_UNAVAILABLE: u8 = 18;

const MEDIA_START: u8 = 0x80;
const MEDIA_END: u8 = 0x40;

const OP_RINGING: u8 = 1;
const OP_ACCEPT: u8 = 2;
const OP_REJECT: u8 = 3;
const OP_HANGUP: u8 = 4;
const OP_MODE: u8 = 5;

const MODE_DUPLEX: u8 = 0x01;
const MODE_TFS: u8 = 0x02;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// `n` bytes of padding. Dummy traffic is a packet holding only this.
    Pad(usize),
    Media(Media),
    Report(Report),
    Call(Call),
    Ping { id: u16 },
    /// Answer to a ping; `hold_ms` is how long the responder sat on it.
    Pong { id: u16, hold_ms: u16 },
    /// Acknowledges the [`Call`] record with this sequence number.
    Ack { seq: u8 },
    /// Client to relay: open a pipe to the client with this static key.
    Connect { id: u16, target: [u8; 32] },
    /// Relay to client: the pipe for request `id` exists; packets sent to
    /// the relay with channel ID `pipe` reach the target.
    Connected { id: u16, pipe: u16 },
    /// Relay to client: request `id` failed (reason 1 = target not registered).
    Unavailable { id: u16, reason: u8 },
    /// A kind this implementation does not know; ignored on receipt.
    Unknown { kind: u8, body: Vec<u8> },
}

/// One or more codec frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// First packet of a talk burst.
    pub start: bool,
    /// Last packet of a talk burst.
    pub end: bool,
    /// Media mode ID (0-63), see [`crate::media`].
    pub mode: u8,
    /// Media time of the first frame in units of 20 ms, modulo 2^16.
    pub timestamp: u16,
    /// Frames as laid out for the mode.
    pub frames: Vec<u8>,
}

/// Receiver statistics for the interval since the previous report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Transport packets the sender of this report should have received.
    pub expected: u16,
    /// Transport packets it did receive.
    pub received: u16,
    /// Interarrival jitter estimate in milliseconds.
    pub jitter_ms: u16,
    /// Current jitter buffer depth in milliseconds.
    pub buffer_ms: u16,
}

/// Reliable call-control message: retransmitted until acknowledged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub seq: u8,
    pub op: CallOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOp {
    Ringing,
    Accept,
    Reject { reason: u8 },
    Hangup { reason: u8 },
    /// Announce the sender's transmission mode. With `tfs` the sender keeps
    /// every packet at `tfs_len` plaintext bytes, one per `tfs_interval_ms`.
    Mode { duplex: bool, tfs: bool, tfs_len: u16, tfs_interval_ms: u16 },
}

impl Record {
    fn kind(&self) -> u8 {
        match self {
            Record::Pad(_) => KIND_PAD,
            Record::Media(_) => KIND_MEDIA,
            Record::Report(_) => KIND_REPORT,
            Record::Call(_) => KIND_CALL,
            Record::Ping { .. } => KIND_PING,
            Record::Pong { .. } => KIND_PONG,
            Record::Ack { .. } => KIND_ACK,
            Record::Connect { .. } => KIND_CONNECT,
            Record::Connected { .. } => KIND_CONNECTED,
            Record::Unavailable { .. } => KIND_UNAVAILABLE,
            Record::Unknown { kind, .. } => *kind,
        }
    }

    fn body(&self) -> Result<Vec<u8>> {
        Ok(match self {
            Record::Pad(n) => vec![0; *n],
            Record::Media(m) => {
                if m.mode > 0x3f {
                    return Err(Error::TooLarge("media mode"));
                }
                let flags = if m.start { MEDIA_START } else { 0 } | if m.end { MEDIA_END } else { 0 };
                let mut b = vec![flags | m.mode];
                b.extend_from_slice(&m.timestamp.to_be_bytes());
                b.extend_from_slice(&m.frames);
                b
            }
            Record::Report(r) => [r.expected, r.received, r.jitter_ms, r.buffer_ms]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect(),
            Record::Call(c) => {
                let mut b = vec![c.seq];
                match c.op {
                    CallOp::Ringing => b.push(OP_RINGING),
                    CallOp::Accept => b.push(OP_ACCEPT),
                    CallOp::Reject { reason } => b.extend_from_slice(&[OP_REJECT, reason]),
                    CallOp::Hangup { reason } => b.extend_from_slice(&[OP_HANGUP, reason]),
                    CallOp::Mode { duplex, tfs, tfs_len, tfs_interval_ms } => {
                        let flags =
                            if duplex { MODE_DUPLEX } else { 0 } | if tfs { MODE_TFS } else { 0 };
                        b.extend_from_slice(&[OP_MODE, flags]);
                        b.extend_from_slice(&tfs_len.to_be_bytes());
                        b.extend_from_slice(&tfs_interval_ms.to_be_bytes());
                    }
                }
                b
            }
            Record::Ping { id } => id.to_be_bytes().to_vec(),
            Record::Pong { id, hold_ms } => {
                [id.to_be_bytes(), hold_ms.to_be_bytes()].concat()
            }
            Record::Ack { seq } => vec![*seq],
            Record::Connect { id, target } => [&id.to_be_bytes()[..], target].concat(),
            Record::Connected { id, pipe } => [id.to_be_bytes(), pipe.to_be_bytes()].concat(),
            Record::Unavailable { id, reason } => vec![(id >> 8) as u8, *id as u8, *reason],
            Record::Unknown { kind, body } => {
                if kind & FINAL != 0 {
                    return Err(Error::TooLarge("record kind"));
                }
                body.clone()
            }
        })
    }

    fn parse(kind: u8, body: &[u8]) -> Result<Record> {
        let u16_at = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
        Ok(match (kind, body) {
            (KIND_PAD, _) => Record::Pad(body.len()),
            (KIND_MEDIA, [first, _, _, frames @ ..]) => Record::Media(Media {
                start: first & MEDIA_START != 0,
                end: first & MEDIA_END != 0,
                mode: first & 0x3f,
                timestamp: u16_at(1),
                frames: frames.to_vec(),
            }),
            (KIND_MEDIA, _) => return Err(Error::Malformed("media record")),
            (KIND_REPORT, b) if b.len() >= 8 => Record::Report(Report {
                expected: u16_at(0),
                received: u16_at(2),
                jitter_ms: u16_at(4),
                buffer_ms: u16_at(6),
            }),
            (KIND_REPORT, _) => return Err(Error::Malformed("report record")),
            (KIND_CALL, [seq, op @ ..]) => {
                let op = match op {
                    [OP_RINGING, ..] => CallOp::Ringing,
                    [OP_ACCEPT, ..] => CallOp::Accept,
                    [OP_REJECT, reason, ..] => CallOp::Reject { reason: *reason },
                    [OP_HANGUP, reason, ..] => CallOp::Hangup { reason: *reason },
                    [OP_MODE, flags, l0, l1, i0, i1, ..] => CallOp::Mode {
                        duplex: flags & MODE_DUPLEX != 0,
                        tfs: flags & MODE_TFS != 0,
                        tfs_len: u16::from_be_bytes([*l0, *l1]),
                        tfs_interval_ms: u16::from_be_bytes([*i0, *i1]),
                    },
                    // Unknown operations still need an ACK, so keep the record.
                    _ => return Ok(Record::Unknown { kind, body: body.to_vec() }),
                };
                Record::Call(Call { seq: *seq, op })
            }
            (KIND_CALL, _) => return Err(Error::Malformed("call record")),
            (KIND_PING, b) if b.len() >= 2 => Record::Ping { id: u16_at(0) },
            (KIND_PONG, b) if b.len() >= 4 => Record::Pong { id: u16_at(0), hold_ms: u16_at(2) },
            (KIND_PING | KIND_PONG, _) => return Err(Error::Malformed("ping record")),
            (KIND_ACK, [seq, ..]) => Record::Ack { seq: *seq },
            (KIND_ACK, _) => return Err(Error::Malformed("ack record")),
            (KIND_CONNECT, b) if b.len() >= 34 => {
                let mut target = [0u8; 32];
                target.copy_from_slice(&b[2..34]);
                Record::Connect { id: u16_at(0), target }
            }
            (KIND_CONNECTED, b) if b.len() >= 4 => Record::Connected { id: u16_at(0), pipe: u16_at(2) },
            (KIND_UNAVAILABLE, b) if b.len() >= 3 => Record::Unavailable { id: u16_at(0), reason: b[2] },
            (KIND_CONNECT | KIND_CONNECTED | KIND_UNAVAILABLE, _) => {
                return Err(Error::Malformed("relay record"));
            }
            _ => Record::Unknown { kind, body: body.to_vec() },
        })
    }
}

fn push_with_length(out: &mut Vec<u8>, kind: u8, body: &[u8]) -> Result<()> {
    let len = u8::try_from(body.len()).map_err(|_| Error::TooLarge("record body"))?;
    out.extend_from_slice(&[kind, len]);
    out.extend_from_slice(body);
    Ok(())
}

/// Serialise records into a transport plaintext. The last record uses the
/// length-free form, so only it may exceed 255 body bytes.
pub fn encode(records: &[Record]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let Some((last, head)) = records.split_last() else { return Ok(out) };
    for r in head {
        push_with_length(&mut out, r.kind(), &r.body()?)?;
    }
    out.push(last.kind() | FINAL);
    out.extend_from_slice(&last.body()?);
    Ok(out)
}

/// Serialise records into exactly `len` plaintext bytes, padding as needed
/// (constant-rate mode). Fails if the records do not fit.
pub fn encode_padded(records: &[Record], len: usize) -> Result<Vec<u8>> {
    let exact = encode(records)?;
    // With every record in length form the encoding is one byte longer
    // (or zero bytes long when there are no records).
    let with_lengths = if records.is_empty() { 0 } else { exact.len() + 1 };
    if exact.len() == len {
        return Ok(exact);
    }
    if len < with_lengths || (records.is_empty() && len == 0) {
        return Err(Error::TooLarge("records"));
    }
    let mut out = Vec::with_capacity(len);
    for r in records {
        push_with_length(&mut out, r.kind(), &r.body()?)?;
    }
    if out.len() < len {
        out.push(KIND_PAD | FINAL);
        out.resize(len, 0);
    }
    Ok(out)
}

/// Parse a transport plaintext. An empty plaintext is a valid keepalive.
pub fn decode(mut data: &[u8]) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    while let [first, rest @ ..] = data {
        let kind = first & !FINAL;
        let body = if first & FINAL != 0 {
            data = &[];
            rest
        } else {
            let (len, rest) = rest.split_first().ok_or(Error::Malformed("record length"))?;
            let body = rest.get(..usize::from(*len)).ok_or(Error::Malformed("record length"))?;
            data = &rest[body.len()..];
            body
        };
        records.push(Record::parse(kind, body)?);
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Record> {
        vec![
            Record::Report(Report { expected: 100, received: 97, jitter_ms: 42, buffer_ms: 320 }),
            Record::Call(Call {
                seq: 3,
                op: CallOp::Mode { duplex: false, tfs: true, tfs_len: 39, tfs_interval_ms: 400 },
            }),
            Record::Ping { id: 0xbeef },
            Record::Pong { id: 0xbeef, hold_ms: 12 },
            Record::Ack { seq: 3 },
            Record::Connect { id: 7, target: [9; 32] },
            Record::Connected { id: 7, pipe: 0x4242 },
            Record::Unavailable { id: 7, reason: 1 },
            Record::Media(Media {
                start: true,
                end: false,
                mode: 7,
                timestamp: 0x1234,
                frames: vec![0xaa; 35],
            }),
        ]
    }

    #[test]
    fn round_trip() {
        let bytes = encode(&sample()).unwrap();
        assert_eq!(decode(&bytes).unwrap(), sample());
        assert_eq!(decode(&[]).unwrap(), vec![]);
    }

    #[test]
    fn media_only_costs_four_bytes() {
        let m = sample().pop().unwrap();
        assert_eq!(encode(&[m]).unwrap().len(), 4 + 35);
    }

    #[test]
    fn padded_lengths() {
        let recs = [Record::Ping { id: 1 }];
        let exact = encode(&recs).unwrap().len();
        for len in exact..exact + 40 {
            let bytes = encode_padded(&recs, len).unwrap();
            assert_eq!(bytes.len(), len);
            let mut got = decode(&bytes).unwrap();
            got.retain(|r| !matches!(r, Record::Pad(_)));
            assert_eq!(got, recs);
        }
        assert!(encode_padded(&recs, exact - 1).is_err());
        // Dummy packet: padding only.
        let dummy = encode_padded(&[], 39).unwrap();
        assert_eq!(decode(&dummy).unwrap(), vec![Record::Pad(38)]);
    }

    #[test]
    fn unknown_kinds_are_skipped_not_fatal() {
        let bytes = [0x7e, 2, 1, 2, KIND_ACK | FINAL, 9];
        assert_eq!(
            decode(&bytes).unwrap(),
            vec![Record::Unknown { kind: 0x7e, body: vec![1, 2] }, Record::Ack { seq: 9 }]
        );
    }

    #[test]
    fn truncated_is_an_error() {
        assert!(decode(&[KIND_PING, 2, 0]).is_err());
        assert!(decode(&[KIND_PING]).is_err());
        assert!(decode(&[KIND_MEDIA | FINAL, 7]).is_err());
    }
}
