//! What the window knows and decides: the store, the panel model, the
//! running engine, and what to do when it stops.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use samband_core::{
    CallConfig, CallIn, Command, Event, PROFILES, Peer, Profile, Rate, Role, Route,
};
use samband_panel::Panel;
use samband_proto::handshake::NO_PSK;
use samband_proto::{DIRECT_PORT, RELAY_PORT, base32};
use samband_store::{Contact, Station, Store};

use crate::engine::{Engine, Message, spawn_engine};

pub const STATS_INTERVAL: Duration = Duration::from_millis(200);
/// How long the result of a finished call stays on the panel before the
/// station goes back to standing by.
const ENDED_HOLD: Duration = Duration::from_secs(3);

/// What to do once the running engine has stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Show the outcome, then stand by again.
    Standby,
    /// Place the call the operator asked for.
    Call,
    /// Settings or contacts changed: stand by again at once.
    Restart,
}

/// What the regular pump found that the window has to act on.
#[derive(Default)]
pub struct Pumped {
    /// The peer changed the call's mode: (duplex, constant rate).
    pub mode: Option<(bool, bool)>,
    /// Contact data changed; the list needs redrawing.
    pub contacts_changed: bool,
}

pub struct App {
    /// `None` only after zeroize.
    pub store: Option<Store>,
    pub panel: Panel,
    engine: Option<Engine>,
    pub next: Next,
    standby_at: Option<Instant>,
    pub started: Instant,
    /// Index of the contact selected in the list.
    pub selected: Option<usize>,
    /// Checks callers' codes; kept across calls so a code works only once.
    call_in: Option<Arc<CallIn>>,
    /// The code typed for the call being placed.
    pub call_in_code: Option<u32>,
    /// Why this station must not make calls (failed self-test or store).
    pub blocked: Option<String>,
}

/// Resolve `host`, `host:port` or an IP address, with a default port.
pub fn resolve(text: &str, default_port: u16) -> Result<SocketAddr, String> {
    let text = text.trim();
    [text.to_string(), format!("{text}:{default_port}")]
        .iter()
        .find_map(|candidate| candidate.to_socket_addrs().ok()?.next())
        .ok_or_else(|| format!("cannot resolve '{text}'"))
}

/// A key typed as 64 hex digits (what `sambandd` prints) or as base32.
pub fn parse_key(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    let from_hex = (text.len() == 64).then(|| hex::decode(text).ok()).flatten();
    from_hex.or_else(|| base32::decode(text))?.try_into().ok()
}

impl App {
    pub fn new(store: Result<Store, String>, selftest_failure: Option<String>) -> App {
        let mut panel = Panel::new(STATS_INTERVAL);
        let (store, store_error) = match store {
            Ok(store) => (Some(store), None),
            Err(e) => (None, Some(format!("cannot open the key store: {e}"))),
        };
        let blocked = selftest_failure.or(store_error);
        if let Some(reason) = &blocked {
            panel.failed(reason.clone());
        }
        let mut app = App {
            store,
            panel,
            engine: None,
            next: Next::Standby,
            standby_at: None,
            started: Instant::now(),
            selected: None,
            call_in: None,
            call_in_code: None,
            blocked,
        };
        app.renew_call_in();
        app
    }

    /// The station's settings; defaults after zeroize.
    pub fn station(&self) -> Station {
        self.store.as_ref().map(|s| s.station.clone()).unwrap_or_default()
    }

    pub fn contacts(&self) -> &[Contact] {
        self.store.as_ref().map_or(&[], |s| &s.contacts)
    }

    pub fn contact_by_key(&self, key: &[u8; 32]) -> Option<&Contact> {
        self.contacts().iter().find(|c| c.public_key().as_ref() == Some(key))
    }

    fn usable(&self, contact: &Contact) -> bool {
        contact.public_key().is_some() && !contact.expired(self.station().expiry_days, samband_store::now())
    }

    /// A contact is selected that can be called right now.
    pub fn selected_callable(&self) -> bool {
        self.selected
            .and_then(|i| self.contacts().get(i))
            .is_some_and(|c| self.usable(c) && (!c.direct.is_empty() || !c.relays.is_empty()))
    }

    fn profile(&self) -> &'static Profile {
        Profile::by_name(&self.station().profile).unwrap_or(&PROFILES[3])
    }

    pub fn rate(&self) -> Rate {
        if self.station().auto_rate { Rate::Auto { cap: self.profile() } } else { Rate::Fixed(self.profile()) }
    }

    /// Rebuild the call-in checker after the secret changed.
    pub fn renew_call_in(&mut self) {
        self.call_in = base32::decode(&self.station().call_in_secret)
            .filter(|secret| secret.len() >= 10)
            .map(CallIn::new);
    }

    /// Change the station's settings and save them.
    pub fn update_station(&mut self, change: impl FnOnce(&mut Station)) {
        if let Some(store) = &mut self.store {
            change(&mut store.station);
            if let Err(e) = store.save() {
                self.panel.remark(format!("could not save settings: {e}"));
            }
        }
    }

    fn peer_of(contact: &Contact) -> Option<Peer> {
        Some(Peer { key: contact.public_key()?, psk: contact.secret().unwrap_or(NO_PSK) })
    }

    /// Engine configuration and the route as shown on the panel.
    fn config(&self, role: Role) -> Result<(CallConfig, String, Vec<String>), String> {
        if let Some(reason) = &self.blocked {
            return Err(reason.clone());
        }
        let store = self.store.as_ref().ok_or("no key store")?;
        let station = &store.station;
        let mut remarks = Vec::new();

        let (peers, route, port, shown) = match role {
            Role::Listener => {
                let peers: Vec<Peer> =
                    store.contacts.iter().filter(|c| self.usable(c)).filter_map(Self::peer_of).collect();
                // Register with the first relay, and answer direct calls too.
                let relay = station.relays.first().and_then(|relay| {
                    let key = parse_key(&relay.key);
                    let addr = resolve(&relay.address, RELAY_PORT);
                    match (key, addr) {
                        (Some(key), Ok(addr)) => Some((addr, key, relay.address.clone())),
                        (None, _) => {
                            remarks.push("relay key is not valid; listening directly only".to_string());
                            None
                        }
                        (_, Err(e)) => {
                            remarks.push(format!("relay: {e}; listening directly only"));
                            None
                        }
                    }
                });
                let port = station.listen_port;
                match relay {
                    Some((addr, key, name)) => {
                        (peers, Route::Relay { addr, key }, port, format!("UDP {port} and relay {name}"))
                    }
                    None => (peers, Route::Direct { remote: None }, port, format!("UDP {port}")),
                }
            }
            Role::Caller => {
                let contact =
                    self.selected.and_then(|i| store.contacts.get(i)).ok_or("select a contact to call")?;
                if contact.expired(station.expiry_days, samband_store::now()) {
                    return Err(format!("the pairing with {} has expired; pair again", contact.name));
                }
                let peer = Self::peer_of(contact).ok_or("the contact's key is not valid")?;
                // Direct when the contact has an address, else its relay.
                let (route, shown) = if let Some(direct) = contact.direct.first() {
                    let remote = resolve(direct, DIRECT_PORT)?;
                    (Route::Direct { remote: Some(remote) }, format!("direct to {direct}"))
                } else if let Some(relay) = contact.relays.first() {
                    let key = parse_key(&relay.key).ok_or("the contact's relay key is not valid")?;
                    (
                        Route::Relay { addr: resolve(&relay.address, RELAY_PORT)?, key },
                        format!("relay {}", relay.address),
                    )
                } else {
                    return Err(format!("{} has no direct address and no relay", contact.name));
                };
                (vec![peer], route, 0, shown)
            }
        };
        let cfg = CallConfig {
            identity: store.identity.clone(),
            peers,
            role,
            route,
            bind: SocketAddr::from(([0, 0, 0, 0], port)),
            rate: self.rate(),
            tfs: station.tfs,
            totp_code: self.call_in_code.filter(|_| role == Role::Caller),
            call_in: self.call_in.clone().filter(|_| role == Role::Listener),
            playout_delay_ms: 120,
            drop_percent: 0,
            auto_accept: false,
            duplex: station.duplex,
            stats_interval: STATS_INTERVAL,
        };
        Ok((cfg, shown, remarks))
    }

    pub fn start(&mut self, role: Role) {
        self.standby_at = None;
        self.next = Next::Standby;
        match self.config(role) {
            Ok((cfg, shown, remarks)) => {
                let via_relay = matches!(cfg.route, Route::Relay { .. });
                let peer = (role == Role::Caller).then(|| cfg.peers[0].key);
                self.panel.begin(role, shown, via_relay, peer);
                if role == Role::Listener && cfg.peers.is_empty() {
                    self.panel.remark("no usable contacts yet: pair with a station to receive calls");
                }
                for remark in remarks {
                    self.panel.remark(remark);
                }
                self.engine = Some(spawn_engine(cfg));
            }
            Err(e) => self.panel.failed(e),
        }
    }

    pub fn send(&self, command: Command) {
        if let Some(engine) = &self.engine {
            let _ = engine.commands.send(command);
        }
    }

    /// Stop whatever runs and then do `next`.
    pub fn stop_then(&mut self, next: Next) {
        if self.engine.is_some() {
            self.next = next;
            self.send(Command::Hangup);
        } else {
            match next {
                Next::Call => self.start(Role::Caller),
                Next::Standby | Next::Restart => self.start(Role::Listener),
            }
        }
    }

    /// Take in what the engine reported since the last tick.
    pub fn pump(&mut self) -> Pumped {
        let mut pumped = Pumped::default();
        let mut ended = None;
        let mut accepted = false;
        if let Some(engine) = &self.engine {
            while let Ok(message) = engine.messages.try_recv() {
                match message {
                    Message::Event(event) => {
                        match event {
                            Event::Mode { duplex, tfs } => pumped.mode = Some((duplex, tfs)),
                            Event::Accepted => accepted = true,
                            _ => {}
                        }
                        self.panel.apply(&event);
                    }
                    Message::AudioError(e) => self.panel.remark(format!("audio: {e}")),
                    Message::Ended(result) => ended = Some(result),
                }
            }
        }
        if accepted
            && let (Some(key), Some(store)) = (self.panel.peer, &mut self.store)
            && let Some(contact) = store.contacts.iter_mut().find(|c| c.public_key() == Some(key))
        {
            contact.calls += 1;
            let _ = store.save();
            pumped.contacts_changed = true;
        }
        if let Some(result) = ended {
            self.engine = None;
            match (std::mem::replace(&mut self.next, Next::Standby), result) {
                (Next::Call, _) => self.start(Role::Caller),
                (Next::Restart, _) => self.start(Role::Listener),
                (Next::Standby, Ok(reason)) => {
                    self.panel.ended(reason);
                    self.standby_at = Some(Instant::now() + ENDED_HOLD);
                }
                (Next::Standby, Err(e)) => self.panel.failed(e),
            }
        }
        if self.engine.is_none() && self.standby_at.is_some_and(|at| Instant::now() >= at) {
            self.start(Role::Listener);
        }
        pumped
    }

    /// Destroy all keys and contacts. The station cannot be used afterwards.
    pub fn zeroize(&mut self) -> Result<(), String> {
        self.send(Command::Hangup);
        self.engine = None;
        self.standby_at = None;
        self.call_in = None;
        self.selected = None;
        self.blocked = Some("zeroized: all keys and contacts are destroyed".into());
        let result = self.store.take().map_or(Ok(()), Store::zeroize);
        self.panel = Panel::new(STATS_INTERVAL);
        self.panel.failed("zeroized: all keys and contacts are destroyed. Restart to set up a new station");
        result
    }
}
