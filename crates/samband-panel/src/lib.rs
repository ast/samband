//! UI-neutral view model of the instrument panel.
//!
//! A front end feeds engine [`Event`]s into a [`Panel`] and draws what the
//! panel holds: link state, histories ready to plot, meter levels, the packet
//! strip and a plain-language diagnosis. Nothing here depends on a toolkit,
//! so every platform shows the same instruments with the same behaviour.

mod diagnosis;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub use diagnosis::{Diagnosis, Severity};
use samband_core::{EndReason, Event, PacketMark, Role, Route, Stats};

/// Seconds of history the graphs keep.
pub const HISTORY_SECONDS: f32 = 60.0;
/// Packets shown in the packet strip.
pub const STRIP_PACKETS: usize = 240;
/// Bit rates are averaged over this long, since narrow profiles send a
/// packet only every 400 ms.
const RATE_WINDOW: Duration = Duration::from_secs(2);
/// Meter fall-back speed in dB per second.
const METER_DECAY_DB_PER_S: f32 = 30.0;
pub const METER_FLOOR_DB: f32 = -60.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Nothing configured or started.
    Idle,
    /// Contacting the relay.
    Registering,
    /// Ready to be called.
    Standby,
    /// Handshake sent, no answer yet.
    Calling { attempt: u32 },
    /// Keys agreed, waiting for the callee to answer.
    Secure,
    /// The peer is calling; waiting for the user to answer.
    Ringing,
    /// Call up, audio flowing.
    InCall,
    Ended(EndReason),
    /// The engine could not run at all (socket, audio or configuration).
    Failed(String),
}

impl Link {
    /// Keys are agreed and the peer is authenticated.
    pub fn is_secure(&self) -> bool {
        matches!(self, Link::Secure | Link::Ringing | Link::InCall)
    }

    /// Short label for the state lamp.
    pub fn label(&self) -> &'static str {
        match self {
            Link::Idle => "NO LINK",
            Link::Registering => "REGISTERING",
            Link::Standby => "STANDBY",
            Link::Calling { .. } => "CALLING",
            Link::Secure | Link::InCall => "SECURE",
            Link::Ringing => "INCOMING",
            Link::Ended(_) => "ENDED",
            Link::Failed(_) => "FAULT",
        }
    }
}

/// A bounded history of evenly spaced samples.
#[derive(Debug, Clone)]
pub struct Series {
    values: VecDeque<f32>,
    capacity: usize,
}

impl Series {
    fn new(capacity: usize) -> Self {
        Series { values: VecDeque::with_capacity(capacity), capacity }
    }

    fn push(&mut self, value: f32) {
        if self.values.len() == self.capacity {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    fn clear(&mut self) {
        self.values.clear();
    }

    /// Oldest first.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = f32> + '_ {
        self.values.iter().copied()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn last(&self) -> Option<f32> {
        self.values.back().copied()
    }

    pub fn max(&self) -> f32 {
        self.values.iter().copied().fold(0.0, f32::max)
    }
}

/// A peak meter that jumps up at once and falls back slowly.
#[derive(Debug, Clone, Copy)]
pub struct Meter {
    /// Displayed level in dBFS.
    pub db: f32,
    /// The signal reached full scale recently.
    pub clipped: bool,
    clip_at: Option<Instant>,
}

impl Meter {
    fn new() -> Self {
        Meter { db: METER_FLOOR_DB, clipped: false, clip_at: None }
    }

    fn update(&mut self, peak_db: Option<f32>, dt: f32, now: Instant) {
        let fallen = self.db - METER_DECAY_DB_PER_S * dt;
        self.db = peak_db.map_or(fallen, |p| p.max(fallen)).max(METER_FLOOR_DB);
        if peak_db.is_some_and(|p| p >= -0.2) {
            self.clip_at = Some(now);
        }
        self.clipped = self.clip_at.is_some_and(|t| now.duration_since(t) < Duration::from_secs(2));
    }
}

pub struct Panel {
    pub link: Link,
    pub role: Role,
    /// "DIRECT" or "RELAY", with the address in use.
    pub route: String,
    /// Peer's static public key.
    pub peer: Option<[u8; 32]>,
    /// A pairing secret is configured for this contact.
    pub paired: bool,
    /// First bytes of the handshake hash, identifying this session.
    pub session_id: Option<[u8; 8]>,
    /// Timestamped steps of the current connection attempt, newest last.
    pub log: Vec<(Duration, String)>,
    /// Latest raw measurements.
    pub stats: Option<Stats>,

    pub tx_kbps: Series,
    pub rx_kbps: Series,
    pub loss: Series,
    /// Loss the peer reports for our stream.
    pub peer_loss: Series,
    pub jitter_ms: Series,
    pub rtt_ms: Series,
    pub buffer_ms: Series,
    pub mic: Meter,
    pub speaker: Meter,
    /// Most recent incoming packets, oldest first.
    pub strip: VecDeque<PacketMark>,
    pub diagnosis: Diagnosis,

    started: Instant,
    last_stats_at: Option<Instant>,
    /// Recent (time, tx bps, rx bps) samples for the rate average.
    rates: VecDeque<(Instant, f32, f32)>,
    /// Counters at the previous stats tick, to see what is increasing.
    prev: Option<Stats>,
}

impl Panel {
    /// `stats_interval` is the engine's reporting interval; it sets how many
    /// samples make up the graph history.
    pub fn new(stats_interval: Duration) -> Self {
        let capacity = (HISTORY_SECONDS / stats_interval.as_secs_f32()).ceil() as usize;
        let series = || Series::new(capacity);
        Panel {
            link: Link::Idle,
            role: Role::Listener,
            route: String::new(),
            peer: None,
            paired: false,
            session_id: None,
            log: Vec::new(),
            stats: None,
            tx_kbps: series(),
            rx_kbps: series(),
            loss: series(),
            peer_loss: series(),
            jitter_ms: series(),
            rtt_ms: series(),
            buffer_ms: series(),
            mic: Meter::new(),
            speaker: Meter::new(),
            strip: VecDeque::with_capacity(STRIP_PACKETS),
            diagnosis: Diagnosis::default(),
            started: Instant::now(),
            last_stats_at: None,
            rates: VecDeque::new(),
            prev: None,
        }
    }

    /// The engine is being started for a new listen or call.
    pub fn begin(&mut self, role: Role, route: Route, peer: [u8; 32], paired: bool) {
        self.role = role;
        self.peer = Some(peer);
        self.paired = paired;
        self.route = match route {
            Route::Direct { remote: Some(addr) } => format!("DIRECT {addr}"),
            Route::Direct { remote: None } => "DIRECT".into(),
            Route::Relay { addr, .. } => format!("RELAY {addr}"),
        };
        self.link = match (role, route) {
            (_, Route::Relay { .. }) => Link::Registering,
            (Role::Listener, _) => Link::Standby,
            (Role::Caller, _) => Link::Calling { attempt: 0 },
        };
        self.session_id = None;
        self.stats = None;
        self.prev = None;
        self.last_stats_at = None;
        self.rates.clear();
        for series in [
            &mut self.tx_kbps,
            &mut self.rx_kbps,
            &mut self.loss,
            &mut self.peer_loss,
            &mut self.jitter_ms,
            &mut self.rtt_ms,
            &mut self.buffer_ms,
        ] {
            series.clear();
        }
        self.strip.clear();
        self.mic = Meter::new();
        self.speaker = Meter::new();
        self.log.clear();
        self.started = Instant::now();
        self.note(match role {
            Role::Caller => "call started",
            Role::Listener => "listening",
        });
        self.rediagnose();
    }

    fn note(&mut self, text: impl Into<String>) {
        self.log.push((self.started.elapsed(), text.into()));
    }

    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::Listening(addr) => self.note(format!("socket bound to {addr}")),
            Event::Registered { relay } => {
                self.note(format!("registered at relay {relay}"));
                if self.link == Link::Registering {
                    self.link = match self.role {
                        Role::Listener => Link::Standby,
                        Role::Caller => Link::Calling { attempt: 0 },
                    };
                }
            }
            Event::PipeOpen => self.note("relay opened a pipe to the peer"),
            Event::HandshakeSent { attempt } => {
                self.note(format!("handshake sent, attempt {attempt}"));
                self.link = Link::Calling { attempt: *attempt };
            }
            Event::Secure { remote, handshake_hash } => {
                let mut id = [0u8; 8];
                id.copy_from_slice(&handshake_hash[..8]);
                self.session_id = Some(id);
                self.note(format!("keys agreed with {remote}, peer authenticated"));
                self.link = Link::Secure;
            }
            Event::Incoming => {
                self.note("incoming call");
                self.link = Link::Ringing;
            }
            Event::Accepted => {
                self.note("call accepted");
                self.link = Link::InCall;
            }
            Event::Mode { duplex, tfs } => {
                self.note(format!(
                    "peer set mode: {}, constant rate {}",
                    if *duplex { "duplex" } else { "push-to-talk" },
                    if *tfs { "on" } else { "off" }
                ));
            }
            Event::Profile(profile) => self.note(format!("rate control: now sending {}", profile.name.to_uppercase())),
            Event::Refused { reason } => self.note(format!("call attempt refused: {reason}")),
            Event::Roamed { remote } => self.note(format!("peer moved to {remote}")),
            Event::Stats(stats) => self.on_stats(stats),
        }
        self.rediagnose();
    }

    /// The engine run finished.
    pub fn ended(&mut self, reason: EndReason) {
        self.note(match reason {
            EndReason::LocalHangup => "ended: we hung up",
            EndReason::RemoteHangup => "ended: peer hung up",
            EndReason::Timeout => "ended: link lost",
            EndReason::NoAnswer => "ended: no answer",
            EndReason::Unavailable => "ended: peer not registered at relay",
        });
        self.link = Link::Ended(reason);
        self.mic = Meter::new();
        self.speaker = Meter::new();
        self.rediagnose();
    }

    fn on_stats(&mut self, stats: &Stats) {
        let now = Instant::now();
        let dt = self.last_stats_at.map_or(0.2, |t| now.duration_since(t).as_secs_f32());
        self.last_stats_at = Some(now);

        self.rates.push_back((now, stats.tx_bps as f32, stats.rx_bps as f32));
        while self.rates.front().is_some_and(|(t, ..)| now.duration_since(*t) > RATE_WINDOW) {
            self.rates.pop_front();
        }
        let n = self.rates.len() as f32;
        self.tx_kbps.push(self.rates.iter().map(|r| r.1).sum::<f32>() / n / 1000.0);
        self.rx_kbps.push(self.rates.iter().map(|r| r.2).sum::<f32>() / n / 1000.0);

        let loss = self.recent_loss(&stats.rx_marks);
        self.loss.push(loss);
        self.peer_loss.push(stats.remote.map_or(0.0, |r| {
            if r.expected == 0 {
                0.0
            } else {
                100.0 * f32::from(r.expected.saturating_sub(r.received)) / f32::from(r.expected)
            }
        }));
        self.jitter_ms.push(stats.jitter_ms);
        self.rtt_ms.push(stats.rtt_ms.unwrap_or(0.0));
        self.buffer_ms.push(stats.buffer_ms as f32);
        self.mic.update(stats.mic_dbfs, dt, now);
        self.speaker.update(stats.speaker_dbfs, dt, now);

        self.prev = self.stats.replace(stats.clone());
    }

    /// Add the new marks to the strip and return loss over the strip's most
    /// recent stretch, in percent. Per-interval loss is too coarse when a
    /// profile sends two packets a second.
    fn recent_loss(&mut self, marks: &[PacketMark]) -> f32 {
        for &mark in marks {
            if self.strip.len() == STRIP_PACKETS {
                self.strip.pop_front();
            }
            self.strip.push_back(mark);
        }
        let recent = self.strip.iter().rev().take(50);
        let (mut lost, mut total) = (0u32, 0u32);
        for mark in recent {
            match mark {
                PacketMark::Lost => {
                    lost += 1;
                    total += 1;
                }
                PacketMark::Received => total += 1,
                // A reordered packet fills a slot already counted as lost.
                PacketMark::Reordered => lost = lost.saturating_sub(1),
                PacketMark::Rejected => {}
            }
        }
        if total == 0 { 0.0 } else { 100.0 * lost as f32 / total as f32 }
    }

    fn rediagnose(&mut self) {
        self.diagnosis = diagnosis::diagnose(self, self.prev.as_ref());
    }

    /// The engine stopped with an error instead of running a call.
    pub fn failed(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.note(format!("failed: {error}"));
        self.link = Link::Failed(error);
        self.rediagnose();
    }

    /// Something worth showing in the log that is not an engine event.
    pub fn remark(&mut self, text: impl Into<String>) {
        self.note(text);
    }

    /// Time since the current listen or call started.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// A public key as four groups of four hex digits, for display.
pub fn fingerprint(key: &[u8; 32]) -> String {
    key[..8]
        .chunks(2)
        .map(|pair| format!("{:02X}{:02X}", pair[0], pair[1]))
        .collect::<Vec<_>>()
        .join(" ")
}
