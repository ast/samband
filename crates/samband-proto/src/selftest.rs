//! Known-answer tests for every cryptographic primitive the protocol uses,
//! run at start-up like a built-in test. The vectors come from the
//! primitives' own specifications, not from this implementation.

use blake2::{Blake2s256, Digest};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

use crate::handshake::{Extensions, Flavor, Identity, InitHello, Initiator, RespHello, Responder};
use crate::totp;

pub struct Check {
    pub name: &'static str,
    pub passed: bool,
}

fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap_or("00"), 16).unwrap_or(0))
        .collect()
}

/// RFC 7748 section 6.1: Alice's public key from her private key.
fn x25519() -> bool {
    let secret: [u8; 32] =
        unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").try_into().unwrap_or([0; 32]);
    Identity::from_secret(secret).public().as_slice()
        == unhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
}

/// RFC 8439 section 2.8.2.
fn chacha20_poly1305() -> bool {
    let key = unhex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
    let nonce = unhex("070000004041424344454647");
    let aad = unhex("50515253c0c1c2c3c4c5c6c7");
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
    let Ok(sealed) = cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad }) else {
        return false;
    };
    let tag_ok = sealed.ends_with(&unhex("1ae10b594f09e26a7e902ecbd0600691"));
    let head_ok = sealed.starts_with(&unhex("d31a8d34648e60db7b86afbc53ef7ec2"));
    // And a flipped bit must be rejected.
    let mut tampered = sealed.clone();
    tampered[0] ^= 1;
    let rejects = cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: &tampered, aad: &aad }).is_err();
    tag_ok && head_ok && rejects
}

/// RFC 7693 appendix B.
fn blake2s() -> bool {
    Blake2s256::digest(b"abc").as_slice()
        == unhex("508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982")
}

/// RFC 6238 appendix B, SHA-1 row for T = 59 s.
fn totp() -> bool {
    totp::code(b"12345678901234567890", totp::step(59), 8) == 94_287_082
}

/// A complete handshake and a packet each way; a wrong pairing secret and a
/// tampered packet must both fail.
fn handshake() -> bool {
    let run = || -> crate::Result<bool> {
        let (alice, bob) = (Identity::generate()?, Identity::generate()?);
        let (psk, wrong) = ([7u8; 32], [8u8; 32]);
        let hello = InitHello { channel: 1, timestamp_ms: 1, ext: Extensions::default() };
        let resp_hello = RespHello { channel: 2, ext: Extensions::default() };

        let (mut init, p1) = Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&psk), &hello)?;
        let (resp, _) = Responder::read(Flavor::Peer, &bob, &p1)?;
        let (_, bad) = resp.respond(Some(&wrong), &resp_hello)?;
        let wrong_psk_fails = init.finish(&bad).is_err();

        let (resp, _) = Responder::read(Flavor::Peer, &bob, &p1)?;
        let (mut b, p2) = resp.respond(Some(&psk), &resp_hello)?;
        let (mut a, _) = init.finish(&p2)?;
        let packet = a.seal(b"self-test")?;
        let mut tampered = packet.clone();
        *tampered.last_mut().unwrap_or(&mut 0) ^= 1;
        let tamper_fails = b.open(&tampered).is_err();
        let delivered = b.open(&packet)?.plaintext == b"self-test";
        let replay_fails = b.open(&packet).is_err();
        Ok(wrong_psk_fails && tamper_fails && delivered && replay_fails)
    };
    run().unwrap_or(false)
}

/// Run every check. Callers must refuse to make calls if any fails.
pub fn run() -> Vec<Check> {
    vec![
        Check { name: "X25519", passed: x25519() },
        Check { name: "ChaCha20-Poly1305", passed: chacha20_poly1305() },
        Check { name: "BLAKE2s", passed: blake2s() },
        Check { name: "TOTP (HMAC-SHA-1)", passed: totp() },
        Check { name: "Noise handshake and transport", passed: handshake() },
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_checks_pass() {
        for check in super::run() {
            assert!(check.passed, "{}", check.name);
        }
    }
}
