//! Identity key and contact settings on disk.
//!
//! `SAMBAND_HOME` overrides both directories, which lets two instances run
//! side by side on one machine for testing.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

use samband_core::Identity;
use samband_proto::{DIRECT_PORT, RELAY_PORT, base32};

fn home_dir(xdg_var: &str, fallback: &str) -> PathBuf {
    if let Some(home) = std::env::var_os("SAMBAND_HOME") {
        return PathBuf::from(home);
    }
    let base = std::env::var_os(xdg_var).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback)
    });
    base.join("samband")
}

fn private_dir(path: &PathBuf) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Load the identity key, creating it on first run.
pub fn identity() -> Result<Identity, String> {
    let dir = home_dir("XDG_DATA_HOME", ".local/share");
    let path = dir.join("identity.key");
    if let Ok(text) = std::fs::read_to_string(&path) {
        return parse_key(text.trim())
            .map(Identity::from_secret)
            .ok_or_else(|| format!("{}: not a key file", path.display()));
    }
    private_dir(&dir)?;
    let identity = Identity::generate().map_err(|e| e.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(file, "{}", hex::encode(identity.secret())).map_err(|e| e.to_string())?;
    Ok(identity)
}

pub fn parse_key(text: &str) -> Option<[u8; 32]> {
    hex::decode(text.trim()).ok()?.try_into().ok()
}

/// Resolve `host`, `host:port` or an IP address, with a default port.
pub fn resolve(text: &str, default_port: u16) -> Result<SocketAddr, String> {
    let text = text.trim();
    let candidates = [text.to_string(), format!("{text}:{default_port}")];
    candidates
        .iter()
        .find_map(|c| c.to_socket_addrs().ok()?.next())
        .ok_or_else(|| format!("cannot resolve '{text}'"))
}

/// What the SETUP form holds, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub peer_key: String,
    pub psk: String,
    pub direct_address: String,
    pub relay_address: String,
    pub relay_key: String,
    pub profile: String,
    pub duplex: bool,
    /// Choose the profile automatically, never above `profile`.
    pub auto_rate: bool,
    /// Constant-rate transmission.
    pub tfs: bool,
    /// Base32 secret; when set, callers must present a call-in code.
    pub call_in_secret: String,
}

impl Settings {
    fn path() -> PathBuf {
        home_dir("XDG_CONFIG_HOME", ".config").join("settings.conf")
    }

    pub fn load() -> Self {
        let text = std::fs::read_to_string(Self::path()).unwrap_or_default();
        let map: BTreeMap<&str, &str> = text
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let get = |key: &str| map.get(key).copied().unwrap_or("").to_string();
        Settings {
            peer_key: get("peer_key"),
            psk: get("psk"),
            direct_address: get("direct_address"),
            relay_address: get("relay_address"),
            relay_key: get("relay_key"),
            profile: map.get("profile").copied().unwrap_or("p3").to_string(),
            duplex: map.get("duplex").copied() != Some("false"),
            auto_rate: map.get("auto_rate").copied() == Some("true"),
            tfs: map.get("tfs").copied() == Some("true"),
            call_in_secret: get("call_in_secret"),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            private_dir(&dir.to_path_buf())?;
        }
        let text = format!(
            "peer_key = {}\npsk = {}\ndirect_address = {}\nrelay_address = {}\nrelay_key = {}\nprofile = {}\nduplex = {}\nauto_rate = {}\ntfs = {}\ncall_in_secret = {}\n",
            self.peer_key,
            self.psk,
            self.direct_address,
            self.relay_address,
            self.relay_key,
            self.profile,
            self.duplex,
            self.auto_rate,
            self.tfs,
            self.call_in_secret
        );
        // The pairing secret is in here, so keep the file private.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        file.write_all(text.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn peer(&self) -> Result<[u8; 32], String> {
        parse_key(&self.peer_key).ok_or_else(|| "the contact's key must be 64 hex digits".to_string())
    }

    /// Pairing secret; `None` when the field is empty.
    pub fn pairing_secret(&self) -> Result<Option<[u8; 32]>, String> {
        if self.psk.trim().is_empty() {
            return Ok(None);
        }
        parse_key(&self.psk).map(Some).ok_or_else(|| "the pairing secret must be 64 hex digits".to_string())
    }

    /// Call-in secret; `None` when the field is empty.
    pub fn call_in(&self) -> Result<Option<Vec<u8>>, String> {
        if self.call_in_secret.trim().is_empty() {
            return Ok(None);
        }
        base32::decode(&self.call_in_secret)
            .filter(|secret| secret.len() >= 10)
            .map(Some)
            .ok_or_else(|| "the call-in secret must be base32, at least 16 characters".to_string())
    }

    pub fn relay(&self) -> Result<Option<(SocketAddr, [u8; 32])>, String> {
        if self.relay_address.trim().is_empty() {
            return Ok(None);
        }
        let key = parse_key(&self.relay_key).ok_or("the relay key must be 64 hex digits")?;
        Ok(Some((resolve(&self.relay_address, RELAY_PORT)?, key)))
    }

    pub fn direct(&self) -> Result<Option<SocketAddr>, String> {
        if self.direct_address.trim().is_empty() {
            return Ok(None);
        }
        resolve(&self.direct_address, DIRECT_PORT).map(Some)
    }
}
