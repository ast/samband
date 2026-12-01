//! Whole calls between two engines over loopback.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use samband_core::audio::{AudioSource, SourceRead};
use samband_core::{CallConfig, CallIn, Command, EndReason, Event, Identity, PROFILES, Peer, Rate, Role, Route};
use samband_proto::totp;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// Speech-like noise in bursts: `talk` chunks of audio, then `pause` chunks
/// of nothing, repeating.
struct Bursts {
    talk: u32,
    pause: u32,
    tick: u32,
}

impl AudioSource for Bursts {
    fn read(&mut self, chunk: &mut [i16]) -> SourceRead {
        let phase = self.tick % (self.talk + self.pause);
        self.tick += 1;
        if phase >= self.talk {
            return SourceRead::Pending;
        }
        let start = self.tick as usize * chunk.len();
        for (i, sample) in chunk.iter_mut().enumerate() {
            let t = (start + i) as f32 / 48_000.0;
            *sample = (6000.0 * (t * 2.0 * std::f32::consts::PI * 180.0).sin() * (t * 19.0).sin()) as i16;
        }
        SourceRead::Chunk
    }
}

struct Station {
    events: mpsc::UnboundedReceiver<Event>,
    commands: mpsc::UnboundedSender<Command>,
    done: tokio::task::JoinHandle<std::io::Result<EndReason>>,
}

impl Station {
    fn start(cfg: CallConfig) -> Station {
        let (event_tx, events) = mpsc::unbounded_channel();
        let (commands, command_rx) = mpsc::unbounded_channel();
        let source = Bursts { talk: 50, pause: 50, tick: 0 };
        let done = tokio::spawn(samband_core::run(cfg, Some(Box::new(source)), None, event_tx, command_rx));
        Station { events, commands, done }
    }

    /// Wait up to `limit` for an event matching `wanted`.
    async fn wait_for(&mut self, limit: Duration, wanted: impl Fn(&Event) -> bool) -> Option<Event> {
        tokio::time::timeout(limit, async {
            loop {
                match self.events.recv().await {
                    Some(event) if wanted(&event) => return Some(event),
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    async fn hang_up(self) -> EndReason {
        let _ = self.commands.send(Command::Hangup);
        tokio::time::timeout(Duration::from_secs(8), self.done).await.expect("engine stops").unwrap().unwrap()
    }
}

struct Pair {
    alice: Identity,
    bob: Identity,
}

impl Pair {
    fn new() -> Pair {
        Pair { alice: Identity::generate().unwrap(), bob: Identity::generate().unwrap() }
    }

    fn config(&self, role: Role, remote: Option<SocketAddr>, bind: &str) -> CallConfig {
        let (identity, peer) = match role {
            Role::Caller => (self.alice.clone(), *self.bob.public()),
            Role::Listener => (self.bob.clone(), *self.alice.public()),
        };
        CallConfig {
            identity,
            peers: vec![Peer { key: peer, psk: [9; 32] }],
            role,
            route: Route::Direct { remote },
            bind: bind.parse().unwrap(),
            rate: Rate::Fixed(&PROFILES[2]),
            tfs: false,
            totp_code: None,
            call_in: None,
            playout_delay_ms: 80,
            drop_percent: 0,
            auto_accept: true,
            duplex: true,
            stats_interval: Duration::from_millis(500),
        }
    }
}

async fn listening_address(station: &mut Station) -> SocketAddr {
    match station.wait_for(Duration::from_secs(2), |e| matches!(e, Event::Listening(_))).await {
        Some(Event::Listening(addr)) => addr,
        _ => panic!("listener did not bind"),
    }
}

/// (sent by the caller?, datagram length, when)
type Capture = Arc<Mutex<Vec<(bool, usize, Instant)>>>;

/// Forwards datagrams between a caller and `listener`, recording them: what
/// an observer on the path sees.
async fn observer(listener: SocketAddr) -> (SocketAddr, Capture) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let capture = Capture::default();
    let log = capture.clone();
    tokio::spawn(async move {
        let mut caller = None;
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = socket.recv_from(&mut buf).await {
            let from_caller = from != listener;
            if from_caller {
                caller = Some(from);
            }
            log.lock().unwrap().push((from_caller, n, Instant::now()));
            let to = if from_caller { Some(listener) } else { caller };
            if let Some(to) = to {
                let _ = socket.send_to(&buf[..n], to).await;
            }
        }
    });
    (address, capture)
}

#[tokio::test]
async fn constant_rate_hides_talk_bursts() {
    let pair = Pair::new();
    let mut listener = Station::start(pair.config(Role::Listener, None, "127.0.0.1:0"));
    let listener_addr = listening_address(&mut listener).await;
    let (path, capture) = observer(listener_addr).await;

    // Only the caller asks for constant rate; the listener must follow.
    let mut cfg = pair.config(Role::Caller, Some(path), "127.0.0.1:0");
    cfg.tfs = true;
    let mut caller = Station::start(cfg);
    assert!(caller.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Accepted)).await.is_some());
    assert!(
        listener.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Mode { tfs: true, .. })).await.is_some(),
        "listener adopts constant rate"
    );

    // Let the sources go through several talk bursts and pauses.
    let from = Instant::now() + Duration::from_millis(500);
    tokio::time::sleep(Duration::from_millis(4500)).await;
    let until = Instant::now();
    assert_eq!(caller.hang_up().await, EndReason::LocalHangup);

    // Profile p2: 64 bytes of frames per 160 ms. Plaintext 5 + 64 + 12,
    // plus 5 header and 16 tag bytes.
    let expected_len = 5 + 64 + 12 + 21;
    let seen = capture.lock().unwrap().clone();
    for from_caller in [true, false] {
        let packets: Vec<_> =
            seen.iter().filter(|(c, _, at)| *c == from_caller && *at >= from && *at <= until).collect();
        assert!(packets.iter().all(|(_, len, _)| *len == expected_len), "direction {from_caller}: sizes {:?}", packets.iter().map(|p| p.1).collect::<Vec<_>>());
        // 4 s at one packet per 160 ms is 25 packets; talk and pause alike.
        assert!((23..=27).contains(&packets.len()), "direction {from_caller}: {} packets", packets.len());
        let gaps: Vec<u128> = packets.windows(2).map(|w| w[1].2.duration_since(w[0].2).as_millis()).collect();
        assert!(gaps.iter().all(|g| (100..=220).contains(g)), "direction {from_caller}: gaps {gaps:?}");
    }
}

#[tokio::test]
async fn without_constant_rate_bursts_are_visible() {
    // The control for the test above: the same call without the option
    // shows silence on the wire, so the test would catch a no-op.
    let pair = Pair::new();
    let mut listener = Station::start(pair.config(Role::Listener, None, "127.0.0.1:0"));
    let listener_addr = listening_address(&mut listener).await;
    let (path, capture) = observer(listener_addr).await;
    let mut caller = Station::start(pair.config(Role::Caller, Some(path), "127.0.0.1:0"));
    assert!(caller.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Accepted)).await.is_some());
    tokio::time::sleep(Duration::from_millis(4000)).await;
    caller.hang_up().await;

    let seen = capture.lock().unwrap().clone();
    let from_caller: Vec<_> = seen.iter().filter(|(c, ..)| *c).collect();
    let longest_gap =
        from_caller.windows(2).map(|w| w[1].2.duration_since(w[0].2).as_millis()).max().unwrap_or(0);
    assert!(longest_gap > 500, "pauses should show as gaps, longest was {longest_gap} ms");
}

#[tokio::test]
async fn call_in_code_is_required_and_good_for_one_call() {
    let secret = b"an example call-in secret".to_vec();
    let code_now = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        totp::code(&secret, totp::step(now), totp::DIGITS)
    };
    let pair = Pair::new();
    let call_in = CallIn::new(secret.clone());
    let listen = || {
        let mut cfg = pair.config(Role::Listener, None, "127.0.0.1:0");
        cfg.call_in = Some(call_in.clone());
        Station::start(cfg)
    };
    let mut listener = listen();
    let address = listening_address(&mut listener).await;

    let refused = |wanted: &'static str| move |e: &Event| matches!(e, Event::Refused { reason } if reason.contains(wanted));
    let attempt = |code: Option<u32>| {
        let mut cfg = pair.config(Role::Caller, Some(address), "127.0.0.1:0");
        cfg.totp_code = code;
        Station::start(cfg)
    };

    // No code, then a wrong one: no answer at all, and the listener says why.
    let mut caller = attempt(None);
    assert!(listener.wait_for(Duration::from_secs(3), refused("no call-in code")).await.is_some());
    assert!(caller.wait_for(Duration::from_millis(500), |e| matches!(e, Event::Secure { .. })).await.is_none());
    caller.hang_up().await;
    let caller = attempt(Some((code_now() + 1) % 1_000_000));
    assert!(listener.wait_for(Duration::from_secs(3), refused("wrong")).await.is_some());
    caller.hang_up().await;

    // The right code gets through.
    let good = code_now();
    let mut caller = attempt(Some(good));
    assert!(caller.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Accepted)).await.is_some());
    assert_eq!(caller.hang_up().await, EndReason::LocalHangup);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), listener.done).await.unwrap().unwrap().unwrap(),
        EndReason::RemoteHangup
    );

    // The station listens again; the code that just worked is now spent.
    let mut listener = listen();
    let address = listening_address(&mut listener).await;
    let mut cfg = pair.config(Role::Caller, Some(address), "127.0.0.1:0");
    cfg.totp_code = Some(good);
    let caller = Station::start(cfg);
    assert!(listener.wait_for(Duration::from_secs(3), refused("already used")).await.is_some());
    caller.hang_up().await;
}

#[tokio::test]
async fn automatic_rate_steps_down_when_the_peer_reports_loss() {
    let pair = Pair::new();
    let mut listener = Station::start(pair.config(Role::Listener, None, "127.0.0.1:0"));
    let address = listening_address(&mut listener).await;
    let mut cfg = pair.config(Role::Caller, Some(address), "127.0.0.1:0");
    cfg.rate = Rate::Auto { cap: &PROFILES[5] };
    cfg.drop_percent = 40;
    let mut caller = Station::start(cfg);
    // Starts at p3 (two below the cap); two bad reports, 2 s apart, later it
    // must have moved to p2.
    let stepped = caller.wait_for(Duration::from_secs(12), |e| matches!(e, Event::Profile(_))).await;
    assert!(matches!(stepped, Some(Event::Profile(p)) if p.name == "p2"), "{stepped:?}");
    caller.hang_up().await;
}

#[tokio::test]
async fn a_listener_answers_its_contacts_and_nobody_else() {
    let pair = Pair::new();
    let (second, stranger) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut cfg = pair.config(Role::Listener, None, "127.0.0.1:0");
    cfg.peers.push(Peer { key: *second.public(), psk: [4; 32] });
    let mut listener = Station::start(cfg);
    let address = listening_address(&mut listener).await;

    let call_as = |identity: &Identity, psk: [u8; 32]| {
        let mut cfg = pair.config(Role::Caller, Some(address), "127.0.0.1:0");
        cfg.identity = identity.clone();
        cfg.peers = vec![Peer { key: *pair.bob.public(), psk }];
        Station::start(cfg)
    };

    // Someone who is not a contact gets no answer, even with a contact's secret.
    let mut caller = call_as(&stranger, [4; 32]);
    assert!(caller.wait_for(Duration::from_millis(1500), |e| matches!(e, Event::Secure { .. })).await.is_none());
    caller.hang_up().await;

    // The second contact is answered, and the listener says who it is.
    let mut caller = call_as(&second, [4; 32]);
    assert!(caller.wait_for(Duration::from_secs(5), |e| matches!(e, Event::Accepted)).await.is_some());
    let secure = listener.wait_for(Duration::from_secs(1), |e| matches!(e, Event::Secure { .. })).await;
    assert!(matches!(secure, Some(Event::Secure { peer, .. }) if peer == *second.public()));
    caller.hang_up().await;
}
