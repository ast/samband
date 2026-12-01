//! Noise IK handshake producing a [`Session`] (PROTOCOL.md section 4).

use snow::{Builder, HandshakeState};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::session::Session;
use crate::wire::{self, HS_HEADER_LEN, TYPE_HS_INIT, TYPE_HS_RESP};
use crate::{Error, Result, VERSION};

const PEER_PATTERN: &str = "Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const RELAY_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const PEER_PROLOGUE: &[u8] = b"samband v1 peer";
const RELAY_PROLOGUE: &[u8] = b"samband v1 relay";

/// PSK for peers that have no pairing secret.
pub const NO_PSK: [u8; 32] = [0; 32];

const EXT_MODES: u8 = 0x01;
const EXT_FEATURES: u8 = 0x02;
const EXT_TOTP: u8 = 0x03;
/// Extension types with this bit set must be understood by the receiver.
const EXT_CRITICAL: u8 = 0x80;

/// Which of the two handshake variants is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// End to end between two clients: IKpsk2, the PSK is the pairing secret.
    Peer,
    /// Client to relay: IK without PSK.
    Relay,
}

impl Flavor {
    fn pattern(self) -> &'static str {
        match self {
            Flavor::Peer => PEER_PATTERN,
            Flavor::Relay => RELAY_PATTERN,
        }
    }

    fn prologue(self) -> &'static [u8] {
        match self {
            Flavor::Peer => PEER_PROLOGUE,
            Flavor::Relay => RELAY_PROLOGUE,
        }
    }
}

/// A device's long-term X25519 key pair.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Identity {
    secret: [u8; 32],
    #[zeroize(skip)]
    public: [u8; 32],
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let pair = Builder::new(PEER_PATTERN.parse()?).generate_keypair()?;
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&pair.private);
        Ok(Self::from_secret(secret))
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret));
        Identity { secret, public: public.to_bytes() }
    }

    pub fn public(&self) -> &[u8; 32] {
        &self.public
    }

    /// The private key, for sealing into a key store.
    pub fn secret(&self) -> &[u8; 32] {
        &self.secret
    }
}

/// Optional TLV fields of a handshake payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extensions {
    /// Bitmap of media mode IDs the sender can decode (bit n = mode n).
    pub modes: Option<u32>,
    /// Bitmap of optional features, see [`crate::record`] and section 4.4.
    pub features: Option<u32>,
    /// RFC 6238 code proving possession of the call-in secret.
    pub totp: Option<u32>,
    /// Non-critical extensions this implementation does not know.
    pub unknown: Vec<(u8, Vec<u8>)>,
}

impl Extensions {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        for (kind, value) in
            [(EXT_MODES, self.modes), (EXT_FEATURES, self.features), (EXT_TOTP, self.totp)]
        {
            if let Some(v) = value {
                out.extend_from_slice(&[kind, 4]);
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
        for (kind, value) in &self.unknown {
            let len = u8::try_from(value.len()).map_err(|_| Error::TooLarge("extension"))?;
            out.extend_from_slice(&[*kind, len]);
            out.extend_from_slice(value);
        }
        Ok(())
    }

    fn decode(mut data: &[u8]) -> Result<Self> {
        let mut ext = Extensions::default();
        while let [kind, len, rest @ ..] = data {
            let value = rest.get(..usize::from(*len)).ok_or(Error::Malformed("extension"))?;
            data = &rest[value.len()..];
            let word = || -> Result<u32> {
                let bytes = value.try_into().map_err(|_| Error::Malformed("extension"))?;
                Ok(u32::from_be_bytes(bytes))
            };
            match *kind {
                EXT_MODES => ext.modes = Some(word()?),
                EXT_FEATURES => ext.features = Some(word()?),
                EXT_TOTP => ext.totp = Some(word()?),
                k if k & EXT_CRITICAL != 0 => return Err(Error::CriticalExtension(k)),
                k => ext.unknown.push((k, value.to_vec())),
            }
        }
        if data.is_empty() { Ok(ext) } else { Err(Error::Malformed("extension")) }
    }
}

/// Payload of the first handshake message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InitHello {
    /// Channel ID the initiator wants to receive this session on.
    pub channel: u16,
    /// Milliseconds since the Unix epoch. A responder rejects an init whose
    /// timestamp is not greater than the last one accepted from the same key.
    pub timestamp_ms: u64,
    pub ext: Extensions,
}

/// Payload of the second handshake message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RespHello {
    /// Channel ID the responder wants to receive this session on.
    pub channel: u16,
    pub ext: Extensions,
}

impl InitHello {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![VERSION];
        out.extend_from_slice(&self.channel.to_be_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        self.ext.encode(&mut out)?;
        Ok(out)
    }

    fn decode(data: &[u8]) -> Result<Self> {
        let (channel, rest) = decode_prefix(data)?;
        let (ts, rest) = rest.split_first_chunk::<8>().ok_or(Error::Malformed("hello"))?;
        Ok(InitHello {
            channel,
            timestamp_ms: u64::from_be_bytes(*ts),
            ext: Extensions::decode(rest)?,
        })
    }
}

impl RespHello {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![VERSION];
        out.extend_from_slice(&self.channel.to_be_bytes());
        self.ext.encode(&mut out)?;
        Ok(out)
    }

    fn decode(data: &[u8]) -> Result<Self> {
        let (channel, rest) = decode_prefix(data)?;
        Ok(RespHello { channel, ext: Extensions::decode(rest)? })
    }
}

/// Version byte and channel ID common to both hello payloads.
fn decode_prefix(data: &[u8]) -> Result<(u16, &[u8])> {
    match data {
        [version, ..] if *version != VERSION => Err(Error::Version(*version)),
        [_, hi, lo, rest @ ..] => Ok((u16::from_be_bytes([*hi, *lo]), rest)),
        _ => Err(Error::Malformed("hello")),
    }
}

fn check_psk(flavor: Flavor, psk: Option<&[u8; 32]>) -> Result<()> {
    if (flavor == Flavor::Peer) == psk.is_some() { Ok(()) } else { Err(Error::Psk) }
}

fn handshake_packet(kind: u8, channel: u16, hs: &mut HandshakeState, payload: &[u8]) -> Result<Vec<u8>> {
    let mut packet = vec![0u8; HS_HEADER_LEN + payload.len() + 128];
    packet[0] = kind << 4;
    packet[1..3].copy_from_slice(&channel.to_be_bytes());
    let n = hs.write_message(payload, &mut packet[HS_HEADER_LEN..])?;
    packet.truncate(HS_HEADER_LEN + n);
    Ok(packet)
}

fn read_handshake_packet(kind: u8, hs: &mut HandshakeState, packet: &[u8]) -> Result<Vec<u8>> {
    wire::expect_type(packet, kind)?;
    let message = packet.get(HS_HEADER_LEN..).ok_or(Error::Truncated)?;
    let mut payload = vec![0u8; message.len()];
    let n = hs.read_message(message, &mut payload)?;
    payload.truncate(n);
    Ok(payload)
}

fn finish(hs: &mut HandshakeState, local_channel: u16, remote_channel: u16) -> Session {
    let (i2r, r2i) = hs.dangerously_get_raw_split();
    let mut hash = [0u8; 32];
    hash.copy_from_slice(hs.get_handshake_hash());
    if hs.is_initiator() {
        Session::new(&i2r, &r2i, local_channel, remote_channel, hash)
    } else {
        Session::new(&r2i, &i2r, local_channel, remote_channel, hash)
    }
}

/// Initiator side: created together with the HS_INIT packet, consumed by the
/// HS_RESP packet.
pub struct Initiator {
    hs: HandshakeState,
    local_channel: u16,
}

impl Initiator {
    /// `psk` must be `Some` for [`Flavor::Peer`] (use [`NO_PSK`] when there
    /// is no pairing secret) and `None` for [`Flavor::Relay`].
    pub fn start(
        flavor: Flavor,
        identity: &Identity,
        remote_static: &[u8; 32],
        psk: Option<&[u8; 32]>,
        hello: &InitHello,
    ) -> Result<(Self, Vec<u8>)> {
        Self::start_inner(flavor, identity, remote_static, psk, hello, None)
    }

    /// As [`start`](Self::start) with a caller-chosen ephemeral key. Only for
    /// generating and checking test vectors.
    #[doc(hidden)]
    pub fn start_deterministic(
        flavor: Flavor,
        identity: &Identity,
        remote_static: &[u8; 32],
        psk: Option<&[u8; 32]>,
        hello: &InitHello,
        ephemeral: &[u8; 32],
    ) -> Result<(Self, Vec<u8>)> {
        Self::start_inner(flavor, identity, remote_static, psk, hello, Some(ephemeral))
    }

    fn start_inner(
        flavor: Flavor,
        identity: &Identity,
        remote_static: &[u8; 32],
        psk: Option<&[u8; 32]>,
        hello: &InitHello,
        ephemeral: Option<&[u8; 32]>,
    ) -> Result<(Self, Vec<u8>)> {
        check_psk(flavor, psk)?;
        let mut builder = Builder::new(flavor.pattern().parse()?)
            .prologue(flavor.prologue())?
            .local_private_key(identity.secret())?
            .remote_public_key(remote_static)?;
        if let Some(psk) = psk {
            builder = builder.psk(2, psk)?;
        }
        if let Some(e) = ephemeral {
            builder = builder.fixed_ephemeral_key_for_testing_only(e);
        }
        let mut hs = builder.build_initiator()?;
        // The receiver's channel is not known yet, so the header carries 0.
        let packet = handshake_packet(TYPE_HS_INIT, 0, &mut hs, &hello.encode()?)?;
        Ok((Initiator { hs, local_channel: hello.channel }, packet))
    }

    /// Channel ID the HS_RESP for this handshake will carry.
    pub fn local_channel(&self) -> u16 {
        self.local_channel
    }

    /// Process HS_RESP and complete the session. A packet that fails to
    /// authenticate leaves the handshake intact, so a forged or corrupted
    /// HS_RESP cannot abort it; keep waiting for the genuine one.
    pub fn finish(&mut self, packet: &[u8]) -> Result<(Session, RespHello)> {
        let hello = RespHello::decode(&read_handshake_packet(TYPE_HS_RESP, &mut self.hs, packet)?)?;
        Ok((finish(&mut self.hs, self.local_channel, hello.channel), hello))
    }
}

/// Responder side: created from the HS_INIT packet. The caller inspects the
/// initiator's key and hello, decides whether to answer, then calls
/// [`respond`](Self::respond).
pub struct Responder {
    hs: HandshakeState,
    flavor: Flavor,
    remote_static: [u8; 32],
    remote_channel: u16,
}

impl Responder {
    pub fn read(flavor: Flavor, identity: &Identity, packet: &[u8]) -> Result<(Self, InitHello)> {
        Self::read_inner(flavor, identity, packet, None)
    }

    /// As [`read`](Self::read) with a caller-chosen ephemeral key. Only for
    /// generating and checking test vectors.
    #[doc(hidden)]
    pub fn read_deterministic(
        flavor: Flavor,
        identity: &Identity,
        packet: &[u8],
        ephemeral: &[u8; 32],
    ) -> Result<(Self, InitHello)> {
        Self::read_inner(flavor, identity, packet, Some(ephemeral))
    }

    fn read_inner(
        flavor: Flavor,
        identity: &Identity,
        packet: &[u8],
        ephemeral: Option<&[u8; 32]>,
    ) -> Result<(Self, InitHello)> {
        let mut builder = Builder::new(flavor.pattern().parse()?)
            .prologue(flavor.prologue())?
            .local_private_key(identity.secret())?;
        if let Some(e) = ephemeral {
            builder = builder.fixed_ephemeral_key_for_testing_only(e);
        }
        let mut hs = builder.build_responder()?;
        let hello = InitHello::decode(&read_handshake_packet(TYPE_HS_INIT, &mut hs, packet)?)?;
        let mut remote_static = [0u8; 32];
        remote_static.copy_from_slice(
            hs.get_remote_static().ok_or_else(|| Error::Handshake("no remote static".into()))?,
        );
        Ok((Responder { hs, flavor, remote_static, remote_channel: hello.channel }, hello))
    }

    /// The initiator's authenticated static public key.
    pub fn remote_static(&self) -> &[u8; 32] {
        &self.remote_static
    }

    /// Produce HS_RESP and the session. `psk` is the pairing secret of the
    /// contact identified by [`remote_static`](Self::remote_static); the same
    /// `Some`/`None` rule as for [`Initiator::start`] applies.
    ///
    /// A replayed HS_INIT gets this far too. The initiator is proven live
    /// (and to hold the PSK) only once the first transport packet from it has
    /// been opened successfully; do not alert the user before that.
    pub fn respond(mut self, psk: Option<&[u8; 32]>, hello: &RespHello) -> Result<(Session, Vec<u8>)> {
        check_psk(self.flavor, psk)?;
        if let Some(psk) = psk {
            self.hs.set_psk(2, psk)?;
        }
        let packet =
            handshake_packet(TYPE_HS_RESP, self.remote_channel, &mut self.hs, &hello.encode()?)?;
        Ok((finish(&mut self.hs, hello.channel, self.remote_channel), packet))
    }
}
