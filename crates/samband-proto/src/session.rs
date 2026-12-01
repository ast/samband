//! Transport encryption for an established session (PROTOCOL.md section 5).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

use crate::replay::ReplayWindow;
use crate::wire::{self, HEADER_LEN, TAG_LEN, TYPE_TRANSPORT};
use crate::{Error, Result};

/// A sender must rekey before using this counter value.
pub const MAX_COUNTER: u64 = 1 << 32;

pub struct Session {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
    send_counter: u64,
    window: ReplayWindow,
    local_channel: u16,
    remote_channel: u16,
    handshake_hash: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
    /// Reconstructed 64-bit packet counter.
    pub counter: u64,
    pub plaintext: Vec<u8>,
}

impl Session {
    pub(crate) fn new(
        send_key: &[u8; 32],
        recv_key: &[u8; 32],
        local_channel: u16,
        remote_channel: u16,
        handshake_hash: [u8; 32],
    ) -> Self {
        Session {
            send: ChaCha20Poly1305::new(Key::from_slice(send_key)),
            recv: ChaCha20Poly1305::new(Key::from_slice(recv_key)),
            send_counter: 0,
            window: ReplayWindow::default(),
            local_channel,
            remote_channel,
            handshake_hash,
        }
    }

    /// Channel ID the peer puts in packets addressed to us.
    pub fn local_channel(&self) -> u16 {
        self.local_channel
    }

    /// Channel ID we put in packets we send.
    pub fn remote_channel(&self) -> u16 {
        self.remote_channel
    }

    /// Noise handshake hash `h`, unique per session and equal on both sides.
    pub fn handshake_hash(&self) -> &[u8; 32] {
        &self.handshake_hash
    }

    /// Counter the next sealed packet will use (also: packets sent so far).
    pub fn send_counter(&self) -> u64 {
        self.send_counter
    }

    /// Highest counter received and authenticated so far.
    pub fn highest_received(&self) -> Option<u64> {
        self.window.highest()
    }

    /// Encrypt `plaintext` (a record sequence, section 6) into a transport
    /// packet.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        if self.send_counter >= MAX_COUNTER {
            return Err(Error::CounterExhausted);
        }
        let counter = self.send_counter;
        let mut packet = Vec::with_capacity(HEADER_LEN + plaintext.len() + TAG_LEN);
        packet.push(TYPE_TRANSPORT << 4);
        packet.extend_from_slice(&self.remote_channel.to_be_bytes());
        packet.extend_from_slice(&(counter as u16).to_be_bytes());
        let ciphertext = self
            .send
            .encrypt(&nonce(counter), Payload { msg: plaintext, aad: &packet[..1] })
            .map_err(|_| Error::TooLarge("plaintext"))?;
        packet.extend_from_slice(&ciphertext);
        self.send_counter += 1;
        Ok(packet)
    }

    /// Authenticate and decrypt a transport packet. The session state only
    /// changes when the packet is genuine and new.
    pub fn open(&mut self, packet: &[u8]) -> Result<Opened> {
        wire::expect_type(packet, TYPE_TRANSPORT)?;
        if packet.len() < HEADER_LEN + TAG_LEN {
            return Err(Error::Truncated);
        }
        let low = u16::from_be_bytes([packet[3], packet[4]]);
        let counter = self.window.reconstruct(low);
        if !self.window.check(counter) {
            return Err(Error::Replay);
        }
        let plaintext = self
            .recv
            .decrypt(&nonce(counter), Payload { msg: &packet[HEADER_LEN..], aad: &packet[..1] })
            .map_err(|_| Error::Auth)?;
        self.window.accept(counter);
        Ok(Opened { counter, plaintext })
    }
}

/// Noise ChaChaPoly nonce: 32 zero bits, then the counter little-endian.
fn nonce(counter: u64) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_le_bytes());
    Nonce::from(n)
}
