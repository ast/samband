//! RFC 6238 time-based one-time codes for the call-in check
//! (PROTOCOL.md section 9.4): HMAC-SHA-1, 30 s steps, 6 digits, which is
//! what authenticator apps and hardware tokens use by default.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

pub const STEP_SECONDS: u64 = 30;
pub const DIGITS: u32 = 6;

/// Time step number for a Unix time in seconds.
pub fn step(unix_seconds: u64) -> u64 {
    unix_seconds / STEP_SECONDS
}

/// The code for one time step (RFC 4226 dynamic truncation).
pub fn code(secret: &[u8], step: u64, digits: u32) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&step.to_be_bytes());
    let hash = mac.finalize().into_bytes();
    let offset = usize::from(hash[19] & 0x0f);
    let word = u32::from_be_bytes([hash[offset], hash[offset + 1], hash[offset + 2], hash[offset + 3]]);
    (word & 0x7fff_ffff) % 10u32.pow(digits)
}

/// The time step for which `candidate` is valid, allowing the clocks to be
/// one step apart either way.
pub fn matching_step(secret: &[u8], unix_seconds: u64, candidate: u32) -> Option<u64> {
    let now = step(unix_seconds);
    [now, now.saturating_sub(1), now + 1]
        .into_iter()
        .find(|&s| code(secret, s, DIGITS) == candidate)
}

/// `otpauth://` URI for enrolling the secret in an authenticator app.
pub fn enrolment_uri(secret: &[u8], label: &str) -> String {
    format!("otpauth://totp/Samband:{label}?secret={}&issuer=Samband", crate::base32::encode(secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vectors() {
        let secret = b"12345678901234567890";
        for (time, expected) in [
            (59u64, 94_287_082u32),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(code(secret, step(time), 8), expected, "time {time}");
        }
    }

    #[test]
    fn accepts_adjacent_steps_only() {
        let secret = b"12345678901234567890";
        let now = 1_800_000_000;
        let good = code(secret, step(now), DIGITS);
        assert_eq!(matching_step(secret, now, good), Some(step(now)));
        assert_eq!(matching_step(secret, now + 30, good), Some(step(now)));
        assert_eq!(matching_step(secret, now - 30, good), Some(step(now)));
        assert_eq!(matching_step(secret, now + 61, good), None);
        assert_eq!(matching_step(secret, now, (good + 1) % 1_000_000), None);
    }
}
