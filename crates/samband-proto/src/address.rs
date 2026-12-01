//! Contact addresses and pairing strings (PROTOCOL.md section 8).
//!
//! ```text
//! samband:<key>?n=<name>&d=<host[:port]>&r=<relay key>@<host[:port]>&s=<pairing secret>
//! ```
//!
//! Keys and the secret are unpadded base32. `d` and `r` may repeat. A string
//! with `s` is a pairing string and must be treated as a secret.

use std::fmt;

use crate::base32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayAddress {
    /// `host` or `host:port` (default port 7919).
    pub host: String,
    pub key: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    pub key: [u8; 32],
    /// What the station calls itself; a hint, not authenticated.
    pub name: Option<String>,
    /// Where the station listens itself: `host` or `host:port` (default 7927).
    pub direct: Vec<String>,
    /// Relays the station is registered with.
    pub relays: Vec<RelayAddress>,
    /// Pairing secret, present only in pairing strings.
    pub secret: Option<[u8; 32]>,
}

const SCHEME: &str = "samband:";

fn key_from(text: &str) -> Option<[u8; 32]> {
    base32::decode(text)?.try_into().ok()
}

fn is_plain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b':' | b'[' | b']')
}

fn escape(text: &str) -> String {
    text.bytes()
        .map(|b| if is_plain(b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn unescape(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

impl Address {
    pub fn parse(text: &str) -> Result<Address, &'static str> {
        let text = text.trim();
        let rest = text
            .get(..SCHEME.len())
            .filter(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
            .map(|_| &text[SCHEME.len()..])
            .ok_or("not a samband: address")?;
        let (key, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut address =
            Address { key: key_from(key).ok_or("the station key is not valid")?, ..Default::default() };
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (name, value) = pair.split_once('=').ok_or("malformed address")?;
            match name {
                "n" => address.name = Some(unescape(value).ok_or("malformed name")?),
                "d" => address.direct.push(unescape(value).ok_or("malformed direct address")?),
                "r" => {
                    let (key, host) = value.split_once('@').ok_or("malformed relay")?;
                    address.relays.push(RelayAddress {
                        key: key_from(key).ok_or("a relay key is not valid")?,
                        host: unescape(host).ok_or("malformed relay address")?,
                    });
                }
                "s" => address.secret = Some(key_from(value).ok_or("the pairing secret is not valid")?),
                // Parameters from a newer version are ignored.
                _ => {}
            }
        }
        Ok(address)
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}{}", base32::encode(&self.key))?;
        let mut separator = '?';
        let mut param = |f: &mut fmt::Formatter<'_>, name: &str, value: String| {
            let result = write!(f, "{separator}{name}={value}");
            separator = '&';
            result
        };
        if let Some(name) = &self.name {
            param(f, "n", escape(name))?;
        }
        for direct in &self.direct {
            param(f, "d", escape(direct))?;
        }
        for relay in &self.relays {
            param(f, "r", format!("{}@{}", base32::encode(&relay.key), escape(&relay.host)))?;
        }
        if let Some(secret) = &self.secret {
            param(f, "s", base32::encode(secret))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let full = Address {
            key: [0x11; 32],
            name: Some("Hemma / köket".into()),
            direct: vec!["home.example.org".into(), "[2001:db8::1]:7927".into()],
            relays: vec![
                RelayAddress { host: "relay.example.org:7919".into(), key: [0x22; 32] },
                RelayAddress { host: "198.51.100.7".into(), key: [0x33; 32] },
            ],
            secret: Some([0x44; 32]),
        };
        let text = full.to_string();
        assert!(text.starts_with("samband:CEIRCEI"), "{text}");
        assert!(text.is_ascii());
        assert_eq!(Address::parse(&text).unwrap(), full);

        let bare = Address { key: [0x55; 32], ..Default::default() };
        assert_eq!(bare.to_string().matches(['?', '&']).count(), 0);
        assert_eq!(Address::parse(&bare.to_string()).unwrap(), bare);
    }

    #[test]
    fn tolerant_where_it_is_safe_and_strict_where_not() {
        let key = base32::encode(&[7u8; 32]);
        let parsed = Address::parse(&format!("  SAMBAND:{}?future=1&d=h  ", key.to_lowercase())).unwrap();
        assert_eq!((parsed.key, parsed.direct), ([7u8; 32], vec!["h".to_string()]));
        assert!(Address::parse(&format!("mailto:{key}")).is_err());
        assert!(Address::parse("samband:TOOSHORT").is_err());
        assert!(Address::parse(&format!("samband:{key}?s=AAAA")).is_err());
        assert!(Address::parse(&format!("samband:{key}?r=nokey")).is_err());
    }
}
