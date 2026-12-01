//! One direct call between two clients over UDP.

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use samband_media::codec::Decoder;
use samband_media::{CHUNK, Packetizer, Playout, Profile, RateController};
use samband_proto::record::{self, Call, CallOp, Media, Record, Report};
use samband_proto::totp;
use samband_proto::{Extensions, Flavor, Identity, InitHello, Initiator, RespHello, Responder, Session, wire};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::audio::{AudioSink, AudioSource, SourceRead};
use crate::stats::{LevelMeter, LossWindow, PacketMark, Stats};

const TICK: Duration = Duration::from_millis(20);
/// Links with multi-second round trips are a design target, so retries are slow.
const HANDSHAKE_RTO: Duration = Duration::from_secs(2);
const HANDSHAKE_RTO_MAX: Duration = Duration::from_secs(8);
const HANDSHAKE_ATTEMPTS: u32 = 8;
const PING_INTERVAL: Duration = Duration::from_secs(5);
const REPORT_INTERVAL: Duration = Duration::from_secs(2);
/// How long after the last media packet the peer still counts as talking.
/// Longer than the longest packet interval.
const RECEIVING_HOLD: Duration = Duration::from_millis(700);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const HANGUP_WAIT: Duration = Duration::from_secs(4);
const IPV4_UDP_HEADERS: usize = 28;
const IPV6_UDP_HEADERS: usize = 48;

const REASON_NORMAL: u8 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Start a call.
    Caller,
    /// Wait for the peer to call.
    Listener,
}

/// How the two clients reach each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Straight UDP. A caller needs the peer's address; a listener does not.
    Direct { remote: Option<SocketAddr> },
    /// Through a relay both sides have a session with.
    Relay { addr: SocketAddr, key: [u8; 32] },
}

/// The call-in secret a listener checks callers' codes against, with the
/// memory that makes each code good for one call only. Keep one instance
/// for as long as the station runs and hand it to every listen.
pub struct CallIn {
    secret: Vec<u8>,
    state: std::sync::Mutex<CallInState>,
}

#[derive(Default)]
struct CallInState {
    /// Time step of the newest code that led to an established call.
    used_step: Option<u64>,
    failures: Vec<Instant>,
}

impl CallIn {
    pub fn new(secret: Vec<u8>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(CallIn { secret, state: Default::default() })
    }
}

/// How the bitrate profile of what we send is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    /// Always this profile.
    Fixed(&'static Profile),
    /// Follow the peer's loss reports, never above `cap`.
    Auto { cap: &'static Profile },
}

/// A contact as the engine needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    /// The contact's static public key.
    pub key: [u8; 32],
    /// Pairing secret, or `samband_proto::handshake::NO_PSK`.
    pub psk: [u8; 32],
}

pub struct CallConfig {
    pub identity: Identity,
    /// A caller calls the first; a listener answers any of them and nobody
    /// else.
    pub peers: Vec<Peer>,
    pub role: Role,
    pub route: Route,
    pub bind: SocketAddr,
    pub rate: Rate,
    /// Constant-rate transmission: hide talk patterns from observers.
    pub tfs: bool,
    /// Caller: the current call-in code, if the peer requires one.
    pub totp_code: Option<u32>,
    /// Listener: require a valid call-in code.
    pub call_in: Option<std::sync::Arc<CallIn>>,
    /// Playout buffer start delay.
    pub playout_delay_ms: u32,
    /// Testing aid: drop this percentage of outgoing packets.
    pub drop_percent: u8,
    /// Answer incoming calls without waiting for [`Command::Accept`].
    pub auto_accept: bool,
    /// Start in full duplex; otherwise simplex (push-to-talk).
    pub duplex: bool,
    /// How often [`Event::Stats`] is emitted.
    pub stats_interval: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Answer the incoming call announced by [`Event::Incoming`].
    Accept,
    Hangup,
    /// Push-to-talk key down or up. Only matters in simplex.
    Talk(bool),
    /// Switch between full duplex and simplex for both sides.
    Duplex(bool),
    /// Change how the profile of what we send is chosen.
    Rate(Rate),
    /// Constant-rate transmission on or off, for both sides.
    Tfs(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    LocalHangup,
    RemoteHangup,
    /// Nothing authentic received from the peer for too long.
    Timeout,
    /// The peer (or the relay) never answered the handshake.
    NoAnswer,
    /// The relay does not know the peer: it is not registered there.
    Unavailable,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// The socket is bound to this address.
    Listening(SocketAddr),
    /// Our session with the relay is up; the peer can now reach us there.
    Registered { relay: SocketAddr },
    /// The relay opened a pipe to the peer.
    PipeOpen,
    /// A handshake packet was sent (attempt counts from 1).
    HandshakeSent { attempt: u32 },
    /// Keys are agreed and the peer, identified by its key, is proven present.
    Secure { peer: [u8; 32], remote: SocketAddr, handshake_hash: [u8; 32] },
    /// The peer is calling and waits for [`Command::Accept`].
    Incoming,
    /// The call was accepted; audio flows.
    Accepted,
    /// The peer changed the call's mode.
    Mode { duplex: bool, tfs: bool },
    /// Rate control changed the profile of what we send.
    Profile(&'static Profile),
    /// A call attempt from the contact was refused.
    Refused { reason: &'static str },
    /// The peer's address changed mid-call.
    Roamed { remote: SocketAddr },
    Stats(Stats),
}

enum Phase {
    /// Listener with no session yet.
    Waiting,
    /// Caller waiting for HS_RESP.
    Calling { handshake: Box<Initiator>, attempt: u32, rto: Duration, retry_at: Instant },
    Active,
}

/// Plaintext bytes a constant-rate packet reserves for control records
/// beside the media record. Control that does not fit waits a packet.
const TFS_CONTROL_ROOM: usize = 12;
/// Wrong call-in codes tolerated per window before attempts are ignored.
const TOTP_MAX_FAILURES: usize = 5;
const TOTP_FAILURE_WINDOW: Duration = Duration::from_secs(300);

/// Constant-rate sending: one packet of `len` plaintext bytes every
/// `interval_units` ticks, whatever there is to say.
struct Tfs {
    len: usize,
    interval_units: u32,
    countdown: u32,
    media: std::collections::VecDeque<Media>,
    /// Control records that did not fit yet.
    deferred: Vec<Record>,
}

impl Tfs {
    fn for_profile(profile: &Profile) -> (usize, u32) {
        let payload = (profile.codec_bitrate() * profile.packet_ms).div_ceil(8000) as usize;
        // Media record in length form (2 + 3 header bytes) plus control room.
        (5 + payload + TFS_CONTROL_ROOM, profile.packet_units() as u32)
    }
}

const RELAY_KEEPALIVE: Duration = Duration::from_secs(25);
/// A relay silent for this long has lost us (restarted); register again.
const RELAY_SILENCE: Duration = Duration::from_secs(70);
const CONNECT_RTO: Duration = Duration::from_secs(2);

/// Our session with the relay and the pipe it gave us.
struct RelayLink {
    addr: SocketAddr,
    key: [u8; 32],
    handshake: Option<Box<Initiator>>,
    session: Option<Session>,
    attempt: u32,
    rto: Duration,
    retry_at: Instant,
    /// Channel ID that labels end-to-end packets on the relayed path.
    pipe: Option<u16>,
    connect_id: u16,
    connect_at: Instant,
    keepalive_at: Instant,
    ping_id: u16,
    last_heard: Instant,
}

struct PendingCall {
    seq: u8,
    op: CallOp,
    sent_at: Option<Instant>,
}

struct Engine {
    cfg: CallConfig,
    socket: UdpSocket,
    events: mpsc::UnboundedSender<Event>,
    source: Option<Box<dyn AudioSource>>,
    sink: Option<Box<dyn AudioSink>>,

    relay: Option<RelayLink>,
    phase: Phase,
    session: Option<Session>,
    remote: Option<SocketAddr>,
    /// Highest HS_INIT timestamp accepted per contact (replay defence).
    init_timestamps: std::collections::HashMap<[u8; 32], u64>,
    /// Key of the contact the current session is with.
    active_peer: Option<[u8; 32]>,
    /// The current session runs through the relay's pipe, not directly.
    via_relay: bool,
    /// The peer has proven it holds the session keys.
    confirmed: bool,
    /// The call is accepted and audio flows.
    accepted: bool,
    secure_since: Option<Instant>,
    last_rx: Instant,
    /// Set once we are hanging up: when to give up waiting for the ACK.
    hangup_deadline: Option<Instant>,

    packetizer: Packetizer,
    playout: Playout,
    /// The source produced audio on the last tick, so a media packet is coming.
    sending_media: bool,
    rate_control: Option<RateController>,
    tfs_wanted: bool,
    tfs: Option<Tfs>,
    /// Time step of the call-in code of the session being set up; it is
    /// marked used once that session is confirmed.
    totp_pending_step: Option<u64>,
    duplex: bool,
    /// Push-to-talk key is down.
    talk: bool,
    /// When the peer's media last arrived.
    last_media_rx: Option<Instant>,
    rx_marks: Vec<PacketMark>,
    source_done: bool,

    // Control plane.
    next_seq: u8,
    pending_calls: Vec<PendingCall>,
    seen_seq: [bool; 256],
    acks: Vec<u8>,
    pongs: Vec<(u16, Instant)>,
    ping_at: Instant,
    ping_sent: Option<(u16, Instant)>,
    next_ping_id: u16,
    report_at: Instant,
    rtt_ms: Option<f32>,
    remote_report: Option<Report>,

    // Measurements.
    stats_at: Instant,
    tx_bytes: usize,
    rx_bytes: usize,
    tx_packets: u64,
    rx_packets: u64,
    auth_failures: u64,
    replays: u64,
    report_loss: LossWindow,
    stats_loss: LossWindow,
    jitter_ms: f32,
    /// Arrival time and media timestamp of the previous media record.
    last_media: Option<(Instant, u16)>,
    mic_level: LevelMeter,
    speaker_level: LevelMeter,

    rng: u64,
}

/// Run one call to completion.
///
/// `source` and `sink` may be absent (listen-only or send-only). Events are
/// best effort: a closed receiver does not stop the call.
pub async fn run(
    cfg: CallConfig,
    source: Option<Box<dyn AudioSource>>,
    sink: Option<Box<dyn AudioSink>>,
    events: mpsc::UnboundedSender<Event>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> io::Result<EndReason> {
    let socket = UdpSocket::bind(cfg.bind).await?;
    let _ = events.send(Event::Listening(socket.local_addr()?));
    let now = Instant::now();
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
    let media_err = |e: samband_media::Error| io::Error::other(e);

    let rate_control = match cfg.rate {
        Rate::Fixed(_) => None,
        Rate::Auto { cap } => Some(RateController::new(cap)),
    };
    let first_profile = match (&rate_control, cfg.rate) {
        (Some(control), _) => control.profile(),
        (None, Rate::Fixed(profile)) => profile,
        (None, Rate::Auto { cap }) => cap,
    };
    let mut engine = Engine {
        packetizer: Packetizer::new(first_profile).map_err(media_err)?,
        playout: Playout::new(cfg.playout_delay_ms),
        cfg,
        socket,
        events,
        source,
        sink,
        relay: None,
        phase: Phase::Waiting,
        session: None,
        remote: None,
        init_timestamps: Default::default(),
        active_peer: None,
        via_relay: false,
        confirmed: false,
        accepted: false,
        secure_since: None,
        last_rx: now,
        hangup_deadline: None,
        sending_media: false,
        rate_control: None,
        tfs_wanted: false,
        tfs: None,
        totp_pending_step: None,
        duplex: false,
        talk: false,
        last_media_rx: None,
        rx_marks: Vec::new(),
        source_done: false,
        next_seq: 0,
        pending_calls: Vec::new(),
        seen_seq: [false; 256],
        acks: Vec::new(),
        pongs: Vec::new(),
        ping_at: now,
        ping_sent: None,
        next_ping_id: 0,
        report_at: now + REPORT_INTERVAL,
        rtt_ms: None,
        remote_report: None,
        stats_at: now,
        tx_bytes: 0,
        rx_bytes: 0,
        tx_packets: 0,
        rx_packets: 0,
        auth_failures: 0,
        replays: 0,
        report_loss: LossWindow::default(),
        stats_loss: LossWindow::default(),
        jitter_ms: 0.0,
        last_media: None,
        mic_level: LevelMeter::default(),
        speaker_level: LevelMeter::default(),
        rng: seed,
    };

    engine.duplex = engine.cfg.duplex;
    engine.tfs_wanted = engine.cfg.tfs;
    engine.rate_control = rate_control;
    engine.stats_at = now + engine.cfg.stats_interval;
    match (engine.cfg.role, engine.cfg.route) {
        (_, Route::Relay { addr, key }) => {
            engine.relay = Some(RelayLink {
                addr,
                key,
                handshake: None,
                session: None,
                attempt: 0,
                rto: HANDSHAKE_RTO,
                retry_at: now,
                pipe: None,
                connect_id: engine.random() as u16,
                connect_at: now,
                keepalive_at: now + RELAY_KEEPALIVE,
                ping_id: 0,
                last_heard: now,
            });
            // A caller goes through the relay. A listener registers there but
            // also answers calls that arrive directly.
            engine.via_relay = engine.cfg.role == Role::Caller;
            engine.remote = Some(addr);
        }
        (Role::Caller, Route::Direct { remote: Some(remote) }) => {
            engine.remote = Some(remote);
            engine.start_handshake(1, HANDSHAKE_RTO).await?;
        }
        (Role::Caller, Route::Direct { remote: None }) => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a direct call needs the peer's address"));
        }
        (Role::Listener, Route::Direct { .. }) => {}
    }

    let mut tick = tokio::time::interval(TICK);
    // Audio must keep its long-term rate even if the task is scheduled late.
    tick.set_missed_tick_behavior(MissedTickBehavior::Burst);
    let mut buf = vec![0u8; 2048];
    let mut commands_open = true;

    loop {
        let ended = tokio::select! {
            _ = tick.tick() => engine.on_tick().await?,
            received = engine.socket.recv_from(&mut buf) => match received {
                Ok((n, from)) => engine.on_packet(&buf[..n], from).await?,
                // ICMP errors surface here on some systems; they say nothing
                // authentic about the peer, so the idle timeout decides.
                Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => None,
                Err(e) => return Err(e),
            },
            command = commands.recv(), if commands_open => match command {
                Some(command) => engine.on_command(command).await?,
                None => { commands_open = false; None }
            },
        };
        if let Some(reason) = ended {
            return Ok(reason);
        }
    }
}

impl Engine {
    fn random(&mut self) -> u64 {
        // xorshift64; only used for channel IDs and simulated loss.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn channel_id(&mut self) -> u16 {
        loop {
            let id = self.random() as u16;
            if id != 0 {
                return id;
            }
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn proto_err(e: samband_proto::Error) -> io::Error {
        io::Error::other(e)
    }

    /// Send an end-to-end packet to the peer, by whichever route is in use.
    async fn send_raw(&mut self, packet: &[u8]) -> io::Result<()> {
        if self.via_relay {
            // On the relayed path the channel field carries the pipe ID.
            let Some((addr, Some(pipe))) = self.relay.as_ref().map(|r| (r.addr, r.pipe)) else { return Ok(()) };
            let mut relabelled = packet.to_vec();
            wire::set_channel(&mut relabelled, pipe).map_err(Self::proto_err)?;
            return self.send_datagram(&relabelled, addr).await;
        }
        let Some(remote) = self.remote else { return Ok(()) };
        self.send_datagram(packet, remote).await
    }

    async fn send_datagram(&mut self, packet: &[u8], remote: SocketAddr) -> io::Result<()> {
        self.tx_packets += 1;
        self.tx_bytes += packet.len() + ip_overhead(&remote);
        if self.cfg.drop_percent > 0 && self.random() % 100 < u64::from(self.cfg.drop_percent) {
            return Ok(());
        }
        match self.socket.send_to(packet, remote).await {
            // A full queue or a vanished route is packet loss, not a fatal error.
            Err(e) if e.kind() != io::ErrorKind::InvalidInput => Ok(()),
            other => other.map(|_| ()),
        }
    }

    async fn send_records(&mut self, records: &[Record]) -> io::Result<()> {
        let plaintext = record::encode(records).map_err(Self::proto_err)?;
        let Some(session) = &mut self.session else { return Ok(()) };
        let packet = session.seal(&plaintext).map_err(Self::proto_err)?;
        self.send_raw(&packet).await
    }

    // ---- Handshake -------------------------------------------------------

    async fn start_handshake(&mut self, attempt: u32, rto: Duration) -> io::Result<()> {
        let hello = InitHello {
            channel: self.channel_id(),
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            ext: Extensions {
                modes: Some(Decoder::supported_modes()),
                totp: self.cfg.totp_code,
                ..Default::default()
            },
        };
        let Some(peer) = self.cfg.peers.first().copied() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no contact to call"));
        };
        self.active_peer = Some(peer.key);
        let (handshake, packet) =
            Initiator::start(Flavor::Peer, &self.cfg.identity, &peer.key, Some(&peer.psk), &hello)
                .map_err(Self::proto_err)?;
        self.phase = Phase::Calling {
            handshake: Box::new(handshake),
            attempt,
            rto,
            retry_at: Instant::now() + rto,
        };
        self.emit(Event::HandshakeSent { attempt });
        self.send_raw(&packet).await
    }

    fn install_session(&mut self, session: Session) {
        self.session = Some(session);
        self.phase = Phase::Active;
        self.confirmed = false;
        self.accepted = false;
        self.pending_calls.clear();
        self.acks.clear();
        self.pongs.clear();
        self.seen_seq = [false; 256];
        self.report_loss.reset();
        self.stats_loss.reset();
        self.last_rx = Instant::now();
        self.ping_at = Instant::now();
    }

    async fn on_hs_resp(&mut self, packet: &[u8]) -> io::Result<()> {
        let pipe = self.via_relay.then(|| self.relay.as_ref().and_then(|r| r.pipe));
        let Phase::Calling { handshake, .. } = &mut self.phase else { return Ok(()) };
        let expected = match pipe {
            Some(pipe) => pipe,
            None => Some(handshake.local_channel()),
        };
        if wire::channel(packet).ok() != expected {
            return Ok(());
        }
        // A forged or damaged response leaves the handshake waiting.
        let Ok((session, _hello)) = handshake.finish(packet) else {
            self.auth_failures += 1;
            return Ok(());
        };
        self.install_session(session);
        // The responder has proven itself by answering.
        self.mark_confirmed();
        // The listener may not alert or accept before it sees a transport
        // packet, so send one at once; it carries the first ping.
        self.flush_control(Instant::now()).await
    }

    async fn on_hs_init(&mut self, packet: &[u8], from: SocketAddr) -> io::Result<()> {
        if !matches!(self.cfg.role, Role::Listener) {
            return Ok(());
        }
        // Through a relay, a call arrives from the relay's address on a pipe
        // named by the channel field. Anything else is a direct call.
        let piped = self.relay.as_ref().is_some_and(|r| r.addr == from);
        let pipe = wire::channel(packet).ok().filter(|&c| c != 0);
        if piped && pipe.is_none() {
            return Ok(());
        }
        // One call at a time: a second contact does not displace a call
        // that is up. (The same contact may renew its session.)
        let busy_with = self.active_peer.filter(|_| self.confirmed);
        let Ok((responder, hello)) = Responder::read(Flavor::Peer, &self.cfg.identity, packet) else {
            self.auth_failures += 1;
            return Ok(());
        };
        let key = *responder.remote_static();
        let Some(peer) = self.cfg.peers.iter().find(|p| p.key == key).copied() else { return Ok(()) };
        if busy_with.is_some_and(|busy| busy != key)
            || self.init_timestamps.get(&key).is_some_and(|&last| hello.timestamp_ms <= last)
        {
            return Ok(());
        }
        let Ok(totp_step) = self.check_call_in_code(hello.ext.totp) else { return Ok(()) };
        let resp = RespHello {
            channel: self.channel_id(),
            ext: Extensions { modes: Some(Decoder::supported_modes()), ..Default::default() },
        };
        let (session, answer) =
            responder.respond(Some(&peer.psk), &resp).map_err(Self::proto_err)?;
        self.init_timestamps.insert(key, hello.timestamp_ms);
        self.active_peer = Some(key);
        self.totp_pending_step = totp_step;
        self.remote = Some(from);
        self.via_relay = piped;
        if piped && let Some(relay) = &mut self.relay {
            relay.pipe = pipe;
        }
        self.install_session(session);
        self.send_raw(&answer).await
    }

    /// Listener: check the caller's call-in code, if we require one. `Ok`
    /// carries the time step the code belongs to; `Err` means refuse
    /// silently (an answer would tell a guesser too much).
    fn check_call_in_code(&mut self, code: Option<u32>) -> Result<Option<u64>, ()> {
        let Some(call_in) = self.cfg.call_in.clone() else { return Ok(None) };
        let mut state = call_in.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        state.failures.retain(|t| now.duration_since(*t) < TOTP_FAILURE_WINDOW);
        if state.failures.len() >= TOTP_MAX_FAILURES {
            self.emit(Event::Refused { reason: "too many wrong call-in codes; ignoring attempts for a while" });
            return Err(());
        }
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let step = code.and_then(|code| totp::matching_step(&call_in.secret, unix, code));
        let reason = match step {
            None if code.is_none() => "caller sent no call-in code",
            None => "wrong call-in code",
            // A code is good for one call. (Retries of the same unanswered
            // attempt are fine: it only counts once the session is up.)
            Some(step) if state.used_step.is_some_and(|used| step <= used) => "call-in code already used",
            Some(step) => return Ok(Some(step)),
        };
        state.failures.push(now);
        self.emit(Event::Refused { reason });
        Err(())
    }

    fn mark_confirmed(&mut self) {
        if self.confirmed {
            return;
        }
        self.confirmed = true;
        if let (Some(step), Some(call_in)) = (self.totp_pending_step.take(), &self.cfg.call_in) {
            call_in.state.lock().unwrap_or_else(|e| e.into_inner()).used_step = Some(step);
        }
        self.secure_since = Some(Instant::now());
        if let (Some(session), Some(remote), Some(peer)) = (&self.session, self.remote, self.active_peer) {
            self.emit(Event::Secure { peer, remote, handshake_hash: *session.handshake_hash() });
        }
        if self.cfg.role == Role::Listener {
            if self.cfg.auto_accept {
                self.accept();
            } else {
                self.queue_call(CallOp::Ringing);
                self.emit(Event::Incoming);
            }
        }
    }

    fn accept(&mut self) {
        if self.cfg.role == Role::Listener && self.confirmed && !self.accepted {
            self.queue_call(CallOp::Accept);
            self.set_accepted();
            // The answering side states the call's mode.
            self.queue_mode();
        }
    }

    fn queue_mode(&mut self) {
        let (tfs_len, tfs_interval_ms) = match &self.tfs {
            Some(tfs) => (tfs.len as u16, (tfs.interval_units * 20) as u16),
            None => (0, 0),
        };
        self.queue_call(CallOp::Mode { duplex: self.duplex, tfs: self.tfs.is_some(), tfs_len, tfs_interval_ms });
    }

    /// Bring constant-rate sending in line with what is wanted and with the
    /// current profile.
    fn update_tfs(&mut self) {
        if !(self.tfs_wanted && self.accepted) {
            self.tfs = None;
            return;
        }
        let (len, interval_units) = Tfs::for_profile(self.packetizer.profile());
        match &mut self.tfs {
            Some(tfs) => {
                tfs.len = len;
                tfs.interval_units = interval_units;
                tfs.countdown = tfs.countdown.min(interval_units);
            }
            None => {
                self.tfs = Some(Tfs {
                    len,
                    interval_units,
                    countdown: interval_units,
                    media: Default::default(),
                    deferred: Vec::new(),
                });
            }
        }
    }

    /// Hand a finished media record to the wire: at once, or into the next
    /// constant-rate slot.
    async fn send_media(&mut self, media: Media, now: Instant) -> io::Result<()> {
        if let Some(tfs) = &mut self.tfs {
            tfs.media.push_back(media);
            // Never let delay build up: with a queue this long something is
            // producing faster than the slots drain.
            while tfs.media.len() > 3 {
                tfs.media.pop_front();
            }
            return Ok(());
        }
        let mut records = self.due_control(now);
        records.push(Record::Media(media));
        self.send_records(&records).await
    }

    /// Send this constant-rate slot's packet: due control, one media record
    /// if there is one, and padding up to the fixed length.
    async fn send_tfs_slot(&mut self, now: Instant) -> io::Result<()> {
        let fresh = self.due_control(now);
        let Some(tfs) = &mut self.tfs else { return Ok(()) };
        let mut control = std::mem::take(&mut tfs.deferred);
        control.extend(fresh);
        let media = tfs.media.pop_front().map(Record::Media);
        let len = tfs.len;
        let plaintext = loop {
            let records: Vec<Record> = control.iter().cloned().chain(media.clone()).collect();
            match record::encode_padded(&records, len) {
                Ok(plaintext) => break plaintext,
                // Too much for one packet: the newest control waits.
                Err(_) => match control.pop() {
                    Some(late) => tfs.deferred.insert(0, late),
                    // Media alone exceeds the slot (profile just changed):
                    // send it as it is rather than lose audio.
                    None => break record::encode(&records).map_err(Self::proto_err)?,
                },
            }
        };
        let Some(session) = &mut self.session else { return Ok(()) };
        let packet = session.seal(&plaintext).map_err(Self::proto_err)?;
        self.send_raw(&packet).await
    }

    async fn switch_profile(&mut self, profile: &'static Profile, now: Instant) -> io::Result<()> {
        if profile.name == self.packetizer.profile().name {
            return Ok(());
        }
        let flushed = self.packetizer.set_profile(profile).map_err(io::Error::other)?;
        if let Some(media) = flushed {
            self.send_media(media, now).await?;
        }
        if self.tfs.is_some() {
            self.update_tfs();
            self.queue_mode();
        }
        self.emit(Event::Profile(profile));
        Ok(())
    }

    async fn on_command(&mut self, command: Command) -> io::Result<Option<EndReason>> {
        match command {
            Command::Accept => self.accept(),
            Command::Hangup => return Ok(self.begin_hangup()),
            Command::Talk(down) => self.talk = down,
            Command::Duplex(duplex) => {
                if self.duplex != duplex {
                    self.duplex = duplex;
                    if self.accepted {
                        self.queue_mode();
                    }
                }
            }
            Command::Rate(Rate::Fixed(profile)) => {
                self.rate_control = None;
                self.switch_profile(profile, Instant::now()).await?;
            }
            Command::Rate(Rate::Auto { cap }) => {
                // Keep the controller's state unless the cap itself changed.
                if self.rate_control.as_ref().is_none_or(|c| c.cap().name != cap.name) {
                    let control = RateController::new(cap);
                    let start = control.profile();
                    self.rate_control = Some(control);
                    self.switch_profile(start, Instant::now()).await?;
                }
            }
            Command::Tfs(on) => {
                if self.tfs_wanted != on {
                    self.tfs_wanted = on;
                    if self.accepted {
                        self.update_tfs();
                        self.queue_mode();
                    }
                }
            }
        }
        Ok(None)
    }

    fn set_accepted(&mut self) {
        if !self.accepted {
            self.accepted = true;
            self.update_tfs();
            self.emit(Event::Accepted);
        }
    }

    // ---- Relay ----------------------------------------------------------

    async fn relay_handshake(&mut self) -> io::Result<()> {
        let hello = InitHello {
            channel: self.channel_id(),
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            ext: Extensions::default(),
        };
        let Some(relay) = &mut self.relay else { return Ok(()) };
        let (handshake, packet) =
            Initiator::start(Flavor::Relay, &self.cfg.identity, &relay.key, None, &hello)
                .map_err(Self::proto_err)?;
        relay.handshake = Some(Box::new(handshake));
        relay.session = None;
        relay.attempt += 1;
        relay.retry_at = Instant::now() + relay.rto;
        relay.rto = (relay.rto * 3 / 2).min(HANDSHAKE_RTO_MAX);
        let addr = relay.addr;
        self.send_datagram(&packet, addr).await
    }

    async fn send_to_relay(&mut self, records: &[Record]) -> io::Result<()> {
        let plaintext = record::encode(records).map_err(Self::proto_err)?;
        let Some(relay) = &mut self.relay else { return Ok(()) };
        let Some(session) = &mut relay.session else { return Ok(()) };
        let packet = session.seal(&plaintext).map_err(Self::proto_err)?;
        let addr = relay.addr;
        self.send_datagram(&packet, addr).await
    }

    async fn send_connect(&mut self) -> io::Result<()> {
        let Some(relay) = &mut self.relay else { return Ok(()) };
        relay.connect_at = Instant::now() + CONNECT_RTO;
        let Some(target) = self.cfg.peers.first().map(|p| p.key) else { return Ok(()) };
        let request = Record::Connect { id: relay.connect_id, target };
        self.send_to_relay(&[request]).await
    }

    /// A packet on our own session with the relay.
    async fn on_relay_packet(&mut self, packet: &[u8]) -> io::Result<Option<EndReason>> {
        let Some(relay) = &mut self.relay else { return Ok(None) };
        if relay.session.is_none() {
            // Waiting for the relay's HS_RESP.
            let Some(handshake) = &mut relay.handshake else { return Ok(None) };
            let Ok((session, _)) = handshake.finish(packet) else { return Ok(None) };
            relay.session = Some(session);
            relay.handshake = None;
            relay.attempt = 0;
            relay.rto = HANDSHAKE_RTO;
            relay.last_heard = Instant::now();
            relay.keepalive_at = Instant::now() + RELAY_KEEPALIVE;
            let (addr, need_pipe) = (relay.addr, relay.pipe.is_none());
            self.emit(Event::Registered { relay: addr });
            if self.cfg.role == Role::Caller && need_pipe {
                self.send_connect().await?;
            }
            return Ok(None);
        }
        let Some(session) = &mut relay.session else { return Ok(None) };
        let Ok(opened) = session.open(packet) else { return Ok(None) };
        relay.last_heard = Instant::now();
        for rec in record::decode(&opened.plaintext).unwrap_or_default() {
            let Some(relay) = &mut self.relay else { break };
            match rec {
                Record::Connected { id, pipe } if id == relay.connect_id && relay.pipe.is_none() => {
                    relay.pipe = Some(pipe);
                    self.emit(Event::PipeOpen);
                    self.start_handshake(1, HANDSHAKE_RTO).await?;
                }
                Record::Unavailable { id, .. } if id == relay.connect_id && relay.pipe.is_none() => {
                    return Ok(Some(EndReason::Unavailable));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    /// Relay timers: registration retries, pipe request retries, keepalive.
    async fn relay_tick(&mut self, now: Instant) -> io::Result<Option<EndReason>> {
        let Some(relay) = &mut self.relay else { return Ok(None) };
        if relay.session.is_none() {
            if now >= relay.retry_at {
                // Give up only if no call is up; an established call may
                // outlive a relay that is restarting.
                if relay.attempt >= HANDSHAKE_ATTEMPTS && self.session.is_none() {
                    return Ok(Some(EndReason::NoAnswer));
                }
                self.relay_handshake().await?;
            }
            return Ok(None);
        }
        if now.duration_since(relay.last_heard) >= RELAY_SILENCE {
            relay.session = None;
            relay.retry_at = now;
            return Ok(None);
        }
        if self.cfg.role == Role::Caller && relay.pipe.is_none() && now >= relay.connect_at {
            self.send_connect().await?;
        } else if now >= relay.keepalive_at {
            relay.keepalive_at = now + RELAY_KEEPALIVE;
            relay.ping_id = relay.ping_id.wrapping_add(1);
            let ping = Record::Ping { id: relay.ping_id };
            self.send_to_relay(&[ping]).await?;
        }
        Ok(None)
    }

    // ---- Receiving -------------------------------------------------------

    async fn on_packet(&mut self, packet: &[u8], from: SocketAddr) -> io::Result<Option<EndReason>> {
        if let Some(relay) = &self.relay
            && from != relay.addr
            && self.cfg.role == Role::Caller
        {
            return Ok(None);
        }
        if let Some(relay) = self.relay.as_ref().filter(|r| r.addr == from) {
            // Packets for our own session with the relay are told apart from
            // piped end-to-end packets by the channel ID.
            let channel = wire::channel(packet).ok();
            let ours = match (&relay.session, &relay.handshake) {
                (Some(session), _) if channel == Some(session.local_channel()) => true,
                (None, Some(handshake)) => channel == Some(handshake.local_channel()),
                _ => false,
            };
            if ours {
                return self.on_relay_packet(packet).await;
            }
        }
        match wire::packet_type(packet) {
            Ok(wire::TYPE_HS_INIT) => self.on_hs_init(packet, from).await?,
            Ok(wire::TYPE_HS_RESP) => self.on_hs_resp(packet).await?,
            Ok(wire::TYPE_TRANSPORT) => return self.on_transport(packet, from).await,
            _ => {}
        }
        Ok(None)
    }

    async fn on_transport(&mut self, packet: &[u8], from: SocketAddr) -> io::Result<Option<EndReason>> {
        let relay_addr = self.relay.as_ref().map(|r| r.addr);
        // A relayed session's packets come from the relay and nowhere else.
        if self.via_relay && relay_addr != Some(from) {
            return Ok(None);
        }
        let pipe = self.via_relay.then(|| self.relay.as_ref().and_then(|r| r.pipe));
        let Some(session) = &mut self.session else { return Ok(None) };
        let expected = match pipe {
            Some(pipe) => pipe,
            None => Some(session.local_channel()),
        };
        if wire::channel(packet).ok() != expected {
            return Ok(None);
        }
        let highest_before = session.highest_received();
        let opened = match session.open(packet) {
            Ok(opened) => opened,
            Err(e) => {
                match e {
                    samband_proto::Error::Replay => self.replays += 1,
                    _ => self.auth_failures += 1,
                }
                self.rx_marks.push(PacketMark::Rejected);
                return Ok(None);
            }
        };
        match highest_before {
            Some(highest) if opened.counter < highest => self.rx_marks.push(PacketMark::Reordered),
            _ => {
                let gap = opened.counter - highest_before.map_or(0, |h| h + 1);
                self.rx_marks.extend(std::iter::repeat_n(PacketMark::Lost, gap.min(500) as usize));
                self.rx_marks.push(PacketMark::Received);
            }
        }
        let now = Instant::now();
        self.last_rx = now;
        self.rx_packets += 1;
        self.rx_bytes += packet.len() + ip_overhead(&from);
        self.report_loss.received();
        self.stats_loss.received();
        // An authentic packet from a new address means the peer moved.
        if self.remote != Some(from) {
            self.remote = Some(from);
            self.emit(Event::Roamed { remote: from });
        }
        self.mark_confirmed();

        // Unknown or malformed contents of an authentic packet are ignored.
        let records = record::decode(&opened.plaintext).unwrap_or_default();
        let mut remote_hangup = false;
        let accepted_before = self.accepted;
        for rec in records {
            match rec {
                Record::Media(media) => {
                    self.update_jitter(now, media.timestamp);
                    self.last_media_rx = (!media.end).then_some(now);
                    self.playout.insert(&media);
                }
                Record::Report(report) => {
                    self.remote_report = Some(report);
                    if report.expected > 0
                        && let Some(control) = &mut self.rate_control
                    {
                        let lost = f32::from(report.expected.saturating_sub(report.received));
                        if let Some(profile) = control.on_report(100.0 * lost / f32::from(report.expected)) {
                            self.switch_profile(profile, now).await?;
                        }
                    }
                }
                Record::Call(Call { seq, op }) => {
                    self.acks.push(seq);
                    if !std::mem::replace(&mut self.seen_seq[usize::from(seq)], true) {
                        match op {
                            CallOp::Accept => self.set_accepted(),
                            CallOp::Hangup { .. } | CallOp::Reject { .. } => remote_hangup = true,
                            CallOp::Mode { duplex, tfs, .. } => {
                                // One switch sets both directions.
                                if self.duplex != duplex || self.tfs_wanted != tfs {
                                    self.duplex = duplex;
                                    self.tfs_wanted = tfs;
                                    self.update_tfs();
                                    self.emit(Event::Mode { duplex, tfs });
                                }
                            }
                            CallOp::Ringing => {}
                        }
                    }
                }
                // A CALL operation we do not know still has to be acknowledged.
                Record::Unknown { kind: 3, body } => self.acks.extend(body.first()),
                Record::Ping { id } => self.pongs.push((id, now)),
                Record::Pong { id, hold_ms } => {
                    if let Some((_, sent)) = self.ping_sent.take_if(|(sent_id, _)| *sent_id == id) {
                        let rtt = now.duration_since(sent).as_secs_f32() * 1000.0 - f32::from(hold_ms);
                        self.rtt_ms = Some(rtt.max(0.0));
                    }
                }
                Record::Ack { seq } => self.pending_calls.retain(|p| p.seq != seq),
                Record::Pad(_)
                | Record::Unknown { .. }
                | Record::Connect { .. }
                | Record::Connected { .. }
                | Record::Unavailable { .. } => {}
            }
        }
        // The answering side's MODE (normally in the same packet as its
        // ACCEPT) sets the call's mode. If we want constant rate and it did
        // not ask for it, ask now.
        if !accepted_before && self.accepted && self.cfg.role == Role::Caller && self.cfg.tfs && self.tfs.is_none() {
            self.tfs_wanted = true;
            self.update_tfs();
            self.queue_mode();
        }
        if remote_hangup {
            // Acknowledge before leaving so the peer can stop retransmitting.
            let records = self.due_control(now);
            self.send_records(&records).await?;
            return Ok(Some(EndReason::RemoteHangup));
        }
        if self.hangup_deadline.is_some() && self.pending_calls.is_empty() {
            return Ok(Some(EndReason::LocalHangup));
        }
        Ok(None)
    }

    /// RFC 3550 interarrival jitter, against the 20 ms media clock.
    fn update_jitter(&mut self, now: Instant, timestamp: u16) {
        if let Some((prev_time, prev_ts)) = self.last_media {
            let arrival = now.duration_since(prev_time).as_secs_f32() * 1000.0;
            let media = f32::from(timestamp.wrapping_sub(prev_ts) as i16) * 20.0;
            self.jitter_ms += ((arrival - media).abs() - self.jitter_ms) / 16.0;
        }
        self.last_media = Some((now, timestamp));
    }

    // ---- Sending ---------------------------------------------------------

    fn queue_call(&mut self, op: CallOp) {
        self.pending_calls.push(PendingCall { seq: self.next_seq, op, sent_at: None });
        self.next_seq = self.next_seq.wrapping_add(1);
    }

    fn begin_hangup(&mut self) -> Option<EndReason> {
        if self.session.is_none() || !self.confirmed {
            return Some(EndReason::LocalHangup);
        }
        if self.hangup_deadline.is_none() {
            self.queue_call(CallOp::Hangup { reason: REASON_NORMAL });
            self.hangup_deadline = Some(Instant::now() + HANGUP_WAIT);
        }
        None
    }

    fn call_rto(&self) -> Duration {
        let rtt = self.rtt_ms.unwrap_or(600.0);
        Duration::from_secs_f32((rtt * 2.5 / 1000.0).clamp(1.0, 10.0))
    }

    /// Control records that are due now.
    fn due_control(&mut self, now: Instant) -> Vec<Record> {
        let mut records: Vec<Record> = Vec::new();
        records.extend(self.acks.drain(..).map(|seq| Record::Ack { seq }));
        records.extend(self.pongs.drain(..).map(|(id, at)| Record::Pong {
            id,
            hold_ms: now.duration_since(at).as_millis().min(u128::from(u16::MAX)) as u16,
        }));
        let rto = self.call_rto();
        for pending in &mut self.pending_calls {
            if pending.sent_at.is_none_or(|at| now.duration_since(at) >= rto) {
                pending.sent_at = Some(now);
                records.push(Record::Call(Call { seq: pending.seq, op: pending.op }));
            }
        }
        if now >= self.ping_at {
            self.ping_at = now + PING_INTERVAL;
            self.next_ping_id = self.next_ping_id.wrapping_add(1);
            self.ping_sent = Some((self.next_ping_id, now));
            records.push(Record::Ping { id: self.next_ping_id });
        }
        if now >= self.report_at {
            self.report_at = now + REPORT_INTERVAL;
            let highest = self.session.as_ref().and_then(Session::highest_received);
            let (expected, received) = self.report_loss.take(highest);
            records.push(Record::Report(Report {
                expected: expected.min(u32::from(u16::MAX)) as u16,
                received: received.min(u32::from(u16::MAX)) as u16,
                jitter_ms: self.jitter_ms.min(f32::from(u16::MAX)) as u16,
                buffer_ms: self.playout.depth_ms().min(u32::from(u16::MAX)) as u16,
            }));
        }
        records
    }

    fn control_is_due(&self, now: Instant) -> bool {
        let rto = self.call_rto();
        !self.acks.is_empty()
            || !self.pongs.is_empty()
            || now >= self.ping_at
            || now >= self.report_at
            || self.pending_calls.iter().any(|p| p.sent_at.is_none_or(|at| now.duration_since(at) >= rto))
    }

    /// Send whatever control is due in a packet of its own. In constant-rate
    /// mode nothing is sent outside the slots; control waits for the next.
    async fn flush_control(&mut self, now: Instant) -> io::Result<()> {
        if self.tfs.is_some() {
            return Ok(());
        }
        let records = self.due_control(now);
        self.send_records(&records).await
    }

    // ---- Timer -----------------------------------------------------------

    async fn on_tick(&mut self) -> io::Result<Option<EndReason>> {
        let now = Instant::now();

        if let Some(reason) = self.relay_tick(now).await? {
            return Ok(Some(reason));
        }
        if let Phase::Calling { attempt, rto, retry_at, .. } = &self.phase {
            if now >= *retry_at {
                if *attempt >= HANDSHAKE_ATTEMPTS {
                    return Ok(Some(EndReason::NoAnswer));
                }
                let (attempt, rto) = (*attempt + 1, (*rto * 3 / 2).min(HANDSHAKE_RTO_MAX));
                self.start_handshake(attempt, rto).await?;
            }
            return Ok(None);
        }
        if self.session.is_none() {
            return Ok(None);
        }

        if let Some(deadline) = self.hangup_deadline
            && now >= deadline
        {
            return Ok(Some(EndReason::LocalHangup));
        }
        if now.duration_since(self.last_rx) >= IDLE_TIMEOUT {
            return Ok(Some(EndReason::Timeout));
        }

        // Outgoing audio.
        let mut media = None;
        if self.accepted && self.hangup_deadline.is_none() && !self.source_done {
            let mut chunk = [0i16; CHUNK];
            let mut read = self.source.as_mut().map_or(SourceRead::Pending, |s| s.read(&mut chunk));
            if matches!(read, SourceRead::Chunk) {
                self.mic_level.feed(&chunk);
                // In simplex the microphone is only on the air while the
                // talk key is held.
                if !self.duplex && !self.talk {
                    read = SourceRead::Pending;
                }
            }
            match read {
                SourceRead::Chunk => {
                    self.sending_media = true;
                    media = self.packetizer.push(&chunk).map_err(io::Error::other)?;
                }
                SourceRead::Pending => {
                    if std::mem::take(&mut self.sending_media) {
                        media = self.packetizer.finish().map_err(io::Error::other)?;
                    }
                    self.packetizer.idle();
                }
                SourceRead::End => {
                    self.source_done = true;
                    self.sending_media = false;
                    media = self.packetizer.finish().map_err(io::Error::other)?;
                    self.begin_hangup();
                }
            }
        } else {
            self.packetizer.idle();
        }

        // Incoming audio.
        if self.accepted {
            let chunk = self.playout.pull();
            self.speaker_level.feed(&chunk);
            if let Some(sink) = &mut self.sink {
                sink.write(&chunk);
            }
        }

        // While media is flowing, control waits for the next media packet
        // instead of costing a packet of its own: on a 2.4 kbit/s link every
        // extra packet is 49 bytes of pure overhead.
        if let Some(media) = media {
            self.send_media(media, now).await?;
        } else if self.tfs.is_none() && !self.sending_media && self.control_is_due(now) {
            self.flush_control(now).await?;
        }
        if let Some(tfs) = &mut self.tfs {
            tfs.countdown = tfs.countdown.saturating_sub(1);
            if tfs.countdown == 0 {
                tfs.countdown = tfs.interval_units;
                self.send_tfs_slot(now).await?;
            }
        }

        if now >= self.stats_at {
            self.emit_stats(now);
        }
        Ok(None)
    }

    fn emit_stats(&mut self, now: Instant) {
        let interval = (now - (self.stats_at - self.cfg.stats_interval)).as_secs_f32();
        self.stats_at = now + self.cfg.stats_interval;
        let bps = |bytes: usize| (bytes as f32 * 8.0 / interval) as u32;
        let highest = self.session.as_ref().and_then(Session::highest_received);
        let (expected, received) = self.stats_loss.take(highest);
        let stats = Stats {
            elapsed: self.secure_since.map_or(Duration::ZERO, |t| now - t),
            profile: self.packetizer.profile().name,
            tx_bps: bps(std::mem::take(&mut self.tx_bytes)),
            rx_bps: bps(std::mem::take(&mut self.rx_bytes)),
            tx_packets: self.tx_packets,
            rx_packets: self.rx_packets,
            rx_loss_percent: if expected == 0 {
                0.0
            } else {
                100.0 * (expected - received) as f32 / expected as f32
            },
            jitter_ms: self.jitter_ms,
            rtt_ms: self.rtt_ms,
            buffer_ms: self.playout.depth_ms(),
            playout: self.playout.stats(),
            auth_failures: self.auth_failures,
            replays: self.replays,
            remote: self.remote_report,
            mic_dbfs: self.mic_level.take_dbfs(),
            speaker_dbfs: self.speaker_level.take_dbfs(),
            duplex: self.duplex,
            tfs: self.tfs.is_some(),
            auto_rate: self.rate_control.is_some(),
            transmitting: self.sending_media,
            receiving: self.last_media_rx.is_some_and(|t| now.duration_since(t) < RECEIVING_HOLD),
            rx_marks: std::mem::take(&mut self.rx_marks),
        };
        self.emit(Event::Stats(stats));
    }
}

fn ip_overhead(addr: &SocketAddr) -> usize {
    if addr.is_ipv4() { IPV4_UDP_HEADERS } else { IPV6_UDP_HEADERS }
}
