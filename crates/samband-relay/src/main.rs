//! `sambandd`: rendezvous and packet relay (PROTOCOL.md section 8).
//!
//! One UDP socket, one task, all state in memory. Restarting loses only
//! registrations, which clients restore by themselves.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use samband_proto::record::{self, Record};
use samband_proto::{Flavor, Identity, RELAY_PORT, RespHello, Responder, Session, wire};
use tokio::net::UdpSocket;

/// A client that has been silent this long is no longer registered.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(120);
const PIPE_TIMEOUT: Duration = Duration::from_secs(120);
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
const MAX_CLIENTS: usize = 10_000;
/// Open pipe requests remembered per client.
const MAX_CONNECTS: usize = 16;

const UNAVAILABLE_NOT_REGISTERED: u8 = 1;
const UNAVAILABLE_BUSY: u8 = 2;

type Key = [u8; 32];

const USAGE: &str = "\
sambandd - Samband rendezvous and relay server

USAGE:
    sambandd run --key FILE [--bind ADDR] [--allow FILE] [--verbose]
    sambandd keygen FILE
    sambandd pubkey FILE

    --key FILE     Relay key file; created if it does not exist.
    --bind ADDR    UDP address to listen on (default [::]:7919).
    --allow FILE   Only serve clients whose public key (hex, one per line)
                   is listed. Without it any client may register.
    --verbose      Log registrations and pipes (key prefixes only).
";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("sambandd: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["keygen", file] => {
            println!("{}", hex(create_key(Path::new(file))?.public()));
            Ok(())
        }
        ["pubkey", file] => {
            println!("{}", hex(read_key(Path::new(file))?.public()));
            Ok(())
        }
        ["run", options @ ..] => serve(options),
        _ => {
            eprint!("{USAGE}");
            Err("invalid arguments".into())
        }
    }
}

fn serve(options: &[&str]) -> Result<(), String> {
    let mut key_file = None;
    let mut bind: SocketAddr = SocketAddr::from(([0u16; 8], RELAY_PORT));
    let mut allow = None;
    let mut verbose = false;
    let mut it = options.iter();
    while let Some(&option) = it.next() {
        let mut value = || it.next().copied().ok_or(format!("{option} needs a value"));
        match option {
            "--key" => key_file = Some(value()?),
            "--bind" => bind = value()?.parse().map_err(|e| format!("--bind: {e}"))?,
            "--allow" => allow = Some(read_allow_list(Path::new(value()?))?),
            "--verbose" => verbose = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    let key_file = Path::new(key_file.ok_or("--key is required")?);
    let identity = if key_file.exists() { read_key(key_file)? } else { create_key(key_file)? };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let socket = UdpSocket::bind(bind).await.map_err(|e| format!("bind {bind}: {e}"))?;
        eprintln!("sambandd listening on {bind}");
        eprintln!("relay public key: {}", hex(identity.public()));
        if let Some(allow) = &allow {
            eprintln!("serving {} allowed client key(s)", allow.len());
        }
        let mut relay = Relay {
            identity,
            socket,
            allow,
            verbose,
            clients: HashMap::new(),
            channels: HashMap::new(),
            init_timestamps: HashMap::new(),
            rng: SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1,
        };
        relay.run().await.map_err(|e| e.to_string())
    })
}

// ---- Keys and files --------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_hex_key(text: &str) -> Option<Key> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

fn create_key(path: &Path) -> Result<Identity, String> {
    let identity = Identity::generate().map_err(|e| e.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(file, "{}", hex(identity.secret())).map_err(|e| e.to_string())?;
    Ok(identity)
}

fn read_key(path: &Path) -> Result<Identity, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_hex_key(&text)
        .map(Identity::from_secret)
        .ok_or_else(|| format!("{}: not a key file (64 hex digits)", path.display()))
}

fn read_allow_list(path: &Path) -> Result<HashSet<Key>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    text.lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
        .map(|line| parse_hex_key(line).ok_or_else(|| format!("{}: bad key '{line}'", path.display())))
        .collect()
}

// ---- Relay -----------------------------------------------------------------

struct Client {
    session: Session,
    addr: SocketAddr,
    last_seen: Instant,
    /// Pipe requests already answered: (request id, pipe ID given to this client).
    connects: Vec<(u16, u16)>,
}

enum Entry {
    /// Channel of a client's own session with the relay.
    Session(Key),
    /// One end of a pipe: packets from `owner` on this channel go out to the
    /// owner of `peer`, relabelled with `peer`.
    Pipe { owner: Key, peer: u16, last_used: Instant },
}

struct Relay {
    identity: Identity,
    socket: UdpSocket,
    allow: Option<HashSet<Key>>,
    verbose: bool,
    clients: HashMap<Key, Client>,
    channels: HashMap<u16, Entry>,
    /// Highest HS_INIT timestamp accepted per client key (replay defence).
    /// Kept after a client times out, bounded by the number of keys served.
    init_timestamps: HashMap<Key, u64>,
    rng: u64,
}

impl Relay {
    async fn run(&mut self) -> std::io::Result<()> {
        let mut buf = vec![0u8; 2048];
        let mut sweep = tokio::time::interval(SWEEP_INTERVAL);
        loop {
            tokio::select! {
                received = self.socket.recv_from(&mut buf) => match received {
                    Ok((n, from)) => self.on_packet(&mut buf[..n], from).await,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset) => {}
                    Err(e) => return Err(e),
                },
                _ = sweep.tick() => self.sweep(),
                _ = tokio::signal::ctrl_c() => return Ok(()),
            }
        }
    }

    fn log(&self, message: impl FnOnce() -> String) {
        if self.verbose {
            eprintln!("{}", message());
        }
    }

    fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// A channel ID not in use on this relay and different from `avoid`.
    fn free_channel(&mut self, avoid: &[u16]) -> Option<u16> {
        if self.channels.len() > 60_000 {
            return None;
        }
        loop {
            let id = self.random() as u16;
            if id != 0 && !self.channels.contains_key(&id) && !avoid.contains(&id) {
                return Some(id);
            }
        }
    }

    async fn send(&self, packet: &[u8], to: SocketAddr) {
        // Send failures are packet loss; the clients' timers deal with it.
        let _ = self.socket.send_to(packet, to).await;
    }

    async fn on_packet(&mut self, packet: &mut [u8], from: SocketAddr) {
        let (Ok(kind), Ok(channel)) = (wire::packet_type(packet), wire::channel(packet)) else { return };
        if kind == wire::TYPE_HS_INIT && channel == 0 {
            return self.on_register(packet, from).await;
        }
        match self.channels.get_mut(&channel) {
            Some(Entry::Session(key)) => {
                let key = *key;
                self.on_client_packet(key, packet, from).await;
            }
            Some(Entry::Pipe { owner, peer, last_used }) => {
                let (owner, peer, now) = (*owner, *peer, Instant::now());
                *last_used = now;
                // Only the registered address of the pipe's owner may feed it.
                let Some(client) = self.clients.get_mut(&owner).filter(|c| c.addr == from) else { return };
                client.last_seen = now;
                let Some(Entry::Pipe { owner: target, last_used, .. }) = self.channels.get_mut(&peer) else {
                    return;
                };
                *last_used = now;
                let Some(to) = self.clients.get(target).map(|c| c.addr) else { return };
                if wire::set_channel(packet, peer).is_ok() {
                    self.send(packet, to).await;
                }
            }
            None => {}
        }
    }

    /// A client opens (or renews) its session with the relay.
    async fn on_register(&mut self, packet: &[u8], from: SocketAddr) {
        let Ok((responder, hello)) = Responder::read(Flavor::Relay, &self.identity, packet) else { return };
        let key = *responder.remote_static();
        if self.allow.as_ref().is_some_and(|allow| !allow.contains(&key)) {
            return;
        }
        if self.init_timestamps.get(&key).is_some_and(|&last| hello.timestamp_ms <= last) {
            return;
        }
        if !self.clients.contains_key(&key) && self.clients.len() >= MAX_CLIENTS {
            return;
        }
        let Some(channel) = self.free_channel(&[]) else { return };
        let Ok((session, answer)) = responder.respond(None, &RespHello { channel, ..Default::default() }) else {
            return;
        };
        self.init_timestamps.insert(key, hello.timestamp_ms);
        // A renewed session replaces the old one; the client's pipes stay.
        let connects = match self.clients.remove(&key) {
            Some(old) => {
                self.channels.remove(&old.session.local_channel());
                old.connects
            }
            None => Vec::new(),
        };
        self.channels.insert(channel, Entry::Session(key));
        self.clients.insert(key, Client { session, addr: from, last_seen: Instant::now(), connects });
        self.log(|| format!("registered {} from {from}", &hex(&key)[..8]));
        self.send(&answer, from).await;
    }

    /// An encrypted request on a client's session with the relay.
    async fn on_client_packet(&mut self, key: Key, packet: &[u8], from: SocketAddr) {
        let Some(client) = self.clients.get_mut(&key) else { return };
        let Ok(opened) = client.session.open(packet) else { return };
        // Authentic: follow the client if its address changed.
        client.addr = from;
        client.last_seen = Instant::now();
        let client_channel = client.session.remote_channel();

        let mut answers = Vec::new();
        for rec in record::decode(&opened.plaintext).unwrap_or_default() {
            match rec {
                Record::Ping { id } => answers.push(Record::Pong { id, hold_ms: 0 }),
                Record::Connect { id, target } => answers.push(self.connect(key, client_channel, id, target)),
                _ => {}
            }
        }
        if answers.is_empty() {
            return;
        }
        let Some(client) = self.clients.get_mut(&key) else { return };
        if let Ok(plaintext) = record::encode(&answers)
            && let Ok(answer) = client.session.seal(&plaintext)
        {
            self.send(&answer, from).await;
        }
    }

    fn connect(&mut self, caller: Key, caller_channel: u16, id: u16, target: Key) -> Record {
        // A repeated request gets the same answer.
        if let Some(&(_, pipe)) =
            self.clients.get(&caller).and_then(|c| c.connects.iter().find(|(i, _)| *i == id))
        {
            return Record::Connected { id, pipe };
        }
        let now = Instant::now();
        let Some(target_channel) = self
            .clients
            .get(&target)
            .filter(|c| now.duration_since(c.last_seen) < CLIENT_TIMEOUT && target != caller)
            .map(|c| c.session.remote_channel())
        else {
            return Record::Unavailable { id, reason: UNAVAILABLE_NOT_REGISTERED };
        };
        // A pipe ID must not collide with the channel either end uses for its
        // own session with us, or the client could not tell them apart.
        let Some(near) = self.free_channel(&[caller_channel, target_channel]) else {
            return Record::Unavailable { id, reason: UNAVAILABLE_BUSY };
        };
        let Some(far) = self.free_channel(&[caller_channel, target_channel, near]) else {
            return Record::Unavailable { id, reason: UNAVAILABLE_BUSY };
        };
        self.channels.insert(near, Entry::Pipe { owner: caller, peer: far, last_used: now });
        self.channels.insert(far, Entry::Pipe { owner: target, peer: near, last_used: now });
        if let Some(client) = self.clients.get_mut(&caller) {
            if client.connects.len() >= MAX_CONNECTS {
                client.connects.remove(0);
            }
            client.connects.push((id, near));
        }
        self.log(|| format!("pipe {} -> {}", &hex(&caller)[..8], &hex(&target)[..8]));
        Record::Connected { id, pipe: near }
    }

    /// Forget clients and pipes that have gone quiet.
    fn sweep(&mut self) {
        let now = Instant::now();
        let before = self.clients.len();
        self.clients.retain(|_, c| now.duration_since(c.last_seen) < CLIENT_TIMEOUT);
        let clients = &self.clients;
        self.channels.retain(|_, entry| match entry {
            Entry::Session(key) => clients.contains_key(key),
            Entry::Pipe { owner, last_used, .. } => {
                clients.contains_key(owner) && now.duration_since(*last_used) < PIPE_TIMEOUT
            }
        });
        // Drop pipe ends whose other end is gone, and stale request memory.
        let live: HashSet<u16> = self.channels.keys().copied().collect();
        self.channels.retain(|_, entry| match entry {
            Entry::Pipe { peer, .. } => live.contains(peer),
            Entry::Session(_) => true,
        });
        let channels = &self.channels;
        for client in self.clients.values_mut() {
            client.connects.retain(|(_, pipe)| channels.contains_key(pipe));
        }
        if self.clients.len() != before {
            self.log(|| format!("{} client(s) registered", self.clients.len()));
        }
    }
}
