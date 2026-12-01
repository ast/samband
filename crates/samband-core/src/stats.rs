//! Per-second measurements a front end can plot or print.

use std::time::Duration;

use samband_media::PlayoutStats;
use samband_proto::Report;

/// What happened to one packet slot of the incoming stream, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketMark {
    Received,
    /// A counter that never arrived (so far).
    Lost,
    /// Arrived after packets with higher counters.
    Reordered,
    /// Failed authentication or was a replay.
    Rejected,
}

#[derive(Debug, Clone)]
pub struct Stats {
    /// Time since the session became secure.
    pub elapsed: Duration,
    pub profile: &'static str,
    /// Bit rates on the wire over the last interval, IP and UDP headers
    /// included.
    pub tx_bps: u32,
    pub rx_bps: u32,
    pub tx_packets: u64,
    pub rx_packets: u64,
    /// Share of the peer's packets that did not arrive in the last interval.
    pub rx_loss_percent: f32,
    /// Interarrival jitter of incoming media (RFC 3550).
    pub jitter_ms: f32,
    pub rtt_ms: Option<f32>,
    /// Audio currently held in the playout buffer.
    pub buffer_ms: u32,
    pub playout: PlayoutStats,
    /// Packets that failed authentication (corruption or tampering).
    pub auth_failures: u64,
    /// Packets rejected as replays or too old.
    pub replays: u64,
    /// Latest receiver report from the peer: what it sees of our stream.
    pub remote: Option<Report>,
    /// Peak levels over the last interval in dBFS; `None` when no audio.
    pub mic_dbfs: Option<f32>,
    pub speaker_dbfs: Option<f32>,
    /// Full duplex (both sides talk) or simplex (push-to-talk).
    pub duplex: bool,
    /// Constant-rate transmission is on.
    pub tfs: bool,
    /// The profile is chosen automatically from the peer's reports.
    pub auto_rate: bool,
    /// We are sending audio right now.
    pub transmitting: bool,
    /// The peer's audio arrived within the last moments.
    pub receiving: bool,
    /// Incoming packets since the previous `Stats`, oldest first.
    pub rx_marks: Vec<PacketMark>,
}

/// Tracks the peak of the audio that passed since the last reading.
#[derive(Default)]
pub(crate) struct LevelMeter {
    peak: Option<u16>,
}

impl LevelMeter {
    pub fn feed(&mut self, chunk: &[i16]) {
        let peak = chunk.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        self.peak = Some(self.peak.map_or(peak, |p| p.max(peak)));
    }

    pub fn take_dbfs(&mut self) -> Option<f32> {
        let peak = self.peak.take()?;
        Some(20.0 * (f32::from(peak.max(1)) / 32768.0).log10())
    }
}

/// Counts packets against the peer's counter to measure loss per interval.
#[derive(Default)]
pub(crate) struct LossWindow {
    base: Option<u64>,
    received: u32,
}

impl LossWindow {
    pub fn received(&mut self) {
        self.received += 1;
    }

    /// Returns (expected, received) since the previous call and starts a new
    /// interval. `highest` is the highest counter seen so far.
    pub fn take(&mut self, highest: Option<u64>) -> (u32, u32) {
        let Some(highest) = highest else { return (0, 0) };
        let expected = match self.base {
            Some(base) => highest.saturating_sub(base),
            None => highest + 1,
        } as u32;
        self.base = Some(highest);
        // Reordering across the interval boundary can make received exceed expected.
        (expected, std::mem::take(&mut self.received).min(expected))
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
