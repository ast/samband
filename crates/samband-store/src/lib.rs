//! The station's identity key, settings and contacts ("key slots") on disk.
//!
//! Two files: `identity.key` in the data directory and `station.toml` in the
//! configuration directory. Both hold secrets and are created private.
//! `SAMBAND_HOME` puts both in one directory, which also lets several
//! stations run on one machine.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use samband_proto::address::{Address, RelayAddress};
use samband_proto::{DIRECT_PORT, Identity, base32};
use serde::{Deserialize, Serialize};

const SECONDS_PER_DAY: u64 = 86_400;

fn default_port() -> u16 {
    DIRECT_PORT
}

fn default_expiry() -> u32 {
    90
}

fn default_profile() -> String {
    "p3".into()
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relay {
    /// `host` or `host:port`.
    pub address: String,
    /// The relay's public key, base32.
    pub key: String,
}

/// Settings of this station.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Station {
    /// What this station calls itself in pairing strings.
    #[serde(default)]
    pub name: String,
    /// UDP port to listen on for direct calls.
    #[serde(default = "default_port")]
    pub listen_port: u16,
    /// Addresses at which others can reach this station directly, if any.
    #[serde(default)]
    pub direct: Vec<String>,
    /// Relays this station registers with.
    #[serde(default)]
    pub relays: Vec<Relay>,
    /// Base32 secret; when set, callers must present a call-in code.
    #[serde(default)]
    pub call_in_secret: String,
    /// Days after pairing at which a contact stops working until paired
    /// again; 0 means never.
    #[serde(default = "default_expiry")]
    pub expiry_days: u32,
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default = "yes")]
    pub duplex: bool,
    #[serde(default)]
    pub auto_rate: bool,
    #[serde(default)]
    pub tfs: bool,
}

impl Default for Station {
    fn default() -> Self {
        Station {
            name: String::new(),
            listen_port: default_port(),
            direct: Vec::new(),
            relays: Vec::new(),
            call_in_secret: String::new(),
            expiry_days: default_expiry(),
            profile: default_profile(),
            duplex: true,
            auto_rate: false,
            tfs: false,
        }
    }
}

/// One contact: a key slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub name: String,
    /// Static public key, base32.
    pub key: String,
    /// Pairing secret, base32; empty if the contact was added without one.
    #[serde(default)]
    pub psk: String,
    #[serde(default)]
    pub direct: Vec<String>,
    #[serde(default)]
    pub relays: Vec<Relay>,
    /// Unix time the pairing secret was set (or the contact added).
    pub paired_at: u64,
    /// Calls completed with this contact.
    #[serde(default)]
    pub calls: u32,
}

impl Contact {
    pub fn public_key(&self) -> Option<[u8; 32]> {
        base32::decode(&self.key)?.try_into().ok()
    }

    /// The pairing secret, if the contact has one.
    pub fn secret(&self) -> Option<[u8; 32]> {
        base32::decode(&self.psk)?.try_into().ok()
    }

    pub fn age_days(&self, now: u64) -> u64 {
        now.saturating_sub(self.paired_at) / SECONDS_PER_DAY
    }

    /// Days left before the slot expires; `None` when slots do not expire.
    pub fn days_left(&self, expiry_days: u32, now: u64) -> Option<i64> {
        (expiry_days > 0).then(|| i64::from(expiry_days) - self.age_days(now) as i64)
    }

    pub fn expired(&self, expiry_days: u32, now: u64) -> bool {
        self.days_left(expiry_days, now).is_some_and(|left| left <= 0)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    station: Station,
    #[serde(default, rename = "contact")]
    contacts: Vec<Contact>,
}

pub struct Store {
    identity_path: PathBuf,
    settings_path: PathBuf,
    pub identity: Identity,
    pub station: Station,
    pub contacts: Vec<Contact>,
}

/// What importing an address or pairing string did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Imported {
    /// Index of the contact in [`Store::contacts`].
    pub index: usize,
    /// A new contact was created (otherwise an existing one was updated).
    pub created: bool,
    /// The string carried a pairing secret, which is now in use.
    pub paired: bool,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn directory(xdg_var: &str, fallback: &str) -> PathBuf {
    if let Some(home) = std::env::var_os("SAMBAND_HOME") {
        return PathBuf::from(home);
    }
    std::env::var_os(xdg_var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
        .join("samband")
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), String> {
    let describe = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(describe)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(describe)?;
    file.write_all(contents).map_err(describe)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

impl Store {
    /// Open the store in the standard directories, creating the identity
    /// key on first use.
    pub fn open() -> Result<Store, String> {
        Self::open_in(
            &directory("XDG_DATA_HOME", ".local/share"),
            &directory("XDG_CONFIG_HOME", ".config"),
        )
    }

    pub fn open_in(data_dir: &Path, config_dir: &Path) -> Result<Store, String> {
        let identity_path = data_dir.join("identity.key");
        let settings_path = config_dir.join("station.toml");
        let identity = match std::fs::read_to_string(&identity_path) {
            Ok(text) => Identity::from_secret(
                unhex(&text).ok_or_else(|| format!("{}: not a key file", identity_path.display()))?,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let identity = Identity::generate().map_err(|e| e.to_string())?;
                write_private(&identity_path, format!("{}\n", hex(identity.secret())).as_bytes())?;
                identity
            }
            Err(e) => return Err(format!("{}: {e}", identity_path.display())),
        };
        let file: File = match std::fs::read_to_string(&settings_path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", settings_path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => File::default(),
            Err(e) => return Err(format!("{}: {e}", settings_path.display())),
        };
        Ok(Store { identity_path, settings_path, identity, station: file.station, contacts: file.contacts })
    }

    pub fn save(&self) -> Result<(), String> {
        let file = File { station: self.station.clone(), contacts: self.contacts.clone() };
        let text = toml::to_string_pretty(&file).map_err(|e| e.to_string())?;
        write_private(&self.settings_path, text.as_bytes())
    }

    /// This station's address. With `secret` it is a pairing string for the
    /// contact that shares that secret.
    pub fn address(&self, secret: Option<[u8; 32]>) -> Address {
        Address {
            key: *self.identity.public(),
            name: Some(self.station.name.trim().to_string()).filter(|n| !n.is_empty()),
            direct: self.station.direct.clone(),
            relays: self
                .station
                .relays
                .iter()
                .filter_map(|r| {
                    Some(RelayAddress { host: r.address.clone(), key: base32::decode(&r.key)?.try_into().ok()? })
                })
                .collect(),
            secret,
        }
    }

    /// Add or update a contact from an address or pairing string.
    pub fn import(&mut self, text: &str) -> Result<Imported, String> {
        let address = Address::parse(text)?;
        if address.key == *self.identity.public() {
            return Err("that is this station's own string".into());
        }
        let key = base32::encode(&address.key);
        let relays: Vec<Relay> = address
            .relays
            .iter()
            .map(|r| Relay { address: r.host.clone(), key: base32::encode(&r.key) })
            .collect();
        let index = self.contacts.iter().position(|c| c.key == key);
        let created = index.is_none();
        let index = index.unwrap_or_else(|| {
            let name = address.name.clone().unwrap_or_else(|| format!("Contact {}", self.contacts.len() + 1));
            self.contacts.push(Contact {
                name,
                key,
                psk: String::new(),
                direct: Vec::new(),
                relays: Vec::new(),
                paired_at: now(),
                calls: 0,
            });
            self.contacts.len() - 1
        });
        let contact = &mut self.contacts[index];
        contact.direct = address.direct;
        contact.relays = relays;
        if let Some(secret) = address.secret {
            contact.psk = base32::encode(&secret);
            // A new secret starts a new cryptoperiod.
            contact.paired_at = now();
            contact.calls = 0;
        }
        self.save()?;
        Ok(Imported { index, created, paired: address.secret.is_some() })
    }

    /// Destroy the identity key, the settings and every contact. The files
    /// are overwritten before they are removed; on flash storage and
    /// copy-on-write file systems old blocks can survive that, so treat
    /// this as denying casual recovery, not forensic recovery.
    pub fn zeroize(self) -> Result<(), String> {
        let mut errors = Vec::new();
        for path in [&self.identity_path, &self.settings_path] {
            if let Ok(meta) = std::fs::metadata(path) {
                let zeros = vec![0u8; meta.len().max(64) as usize];
                let wiped = std::fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .and_then(|mut f| f.write_all(&zeros).and_then(|()| f.sync_all()))
                    .and_then(|()| std::fs::remove_file(path));
                if let Err(e) = wiped {
                    errors.push(format!("{}: {e}", path.display()));
                }
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("samband-store-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn pairing_by_exchanging_strings() {
        let (dir_a, dir_b) = (scratch("a"), scratch("b"));
        let mut a = Store::open_in(&dir_a, &dir_a).unwrap();
        let mut b = Store::open_in(&dir_b, &dir_b).unwrap();
        a.station.name = "Home".into();
        a.station.direct = vec!["home.example.org".into()];
        b.station.name = "Field".into();
        b.station.relays = vec![Relay { address: "relay.example.org".into(), key: base32::encode(&[3; 32]) }];

        // A starts: its address plus a fresh secret.
        let secret = [0x5a; 32];
        let offer = a.address(Some(secret)).to_string();
        let at_b = b.import(&offer).unwrap();
        assert!(at_b.created && at_b.paired);
        assert_eq!(b.contacts[0].name, "Home");
        assert_eq!(b.contacts[0].direct, ["home.example.org"]);

        // B answers with its own address and the same secret.
        let reply = b.address(b.contacts[0].secret()).to_string();
        let at_a = a.import(&reply).unwrap();
        assert!(at_a.created && at_a.paired);
        assert_eq!(a.contacts[0].secret(), Some(secret));
        assert_eq!(a.contacts[0].public_key(), Some(*b.identity.public()));
        assert_eq!(a.contacts[0].relays, b.station.relays);

        // Importing again updates in place; own string is refused.
        assert!(!a.import(&reply).unwrap().created);
        assert_eq!(a.contacts.len(), 1);
        assert!(a.import(&a.address(None).to_string()).is_err());

        // Everything survives a reload.
        let reloaded = Store::open_in(&dir_a, &dir_a).unwrap();
        assert_eq!(reloaded.identity.public(), a.identity.public());
        assert_eq!(reloaded.contacts, a.contacts);
        assert_eq!(reloaded.station, a.station);

        // Files are private.
        use std::os::unix::fs::PermissionsExt;
        for file in ["identity.key", "station.toml"] {
            let mode = std::fs::metadata(dir_a.join(file)).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{file} is readable by others");
        }

        // Zeroize leaves nothing, and the next start is a new station.
        let old_key = *a.identity.public();
        a.zeroize().unwrap();
        assert!(!dir_a.join("identity.key").exists() && !dir_a.join("station.toml").exists());
        let fresh = Store::open_in(&dir_a, &dir_a).unwrap();
        assert_ne!(*fresh.identity.public(), old_key);
        assert!(fresh.contacts.is_empty());
        let _ = (std::fs::remove_dir_all(&dir_a), std::fs::remove_dir_all(&dir_b));
    }

    #[test]
    fn slots_expire() {
        let day = SECONDS_PER_DAY;
        let contact = Contact {
            name: "x".into(),
            key: String::new(),
            psk: String::new(),
            direct: vec![],
            relays: vec![],
            paired_at: 1000 * day,
            calls: 0,
        };
        assert_eq!(contact.days_left(90, 1010 * day), Some(80));
        assert!(!contact.expired(90, 1089 * day));
        assert!(contact.expired(90, 1090 * day));
        assert!(!contact.expired(0, 5000 * day), "expiry off");
    }
}
