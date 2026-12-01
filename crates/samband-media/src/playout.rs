//! Playout (jitter) buffer: orders media records by timestamp, decodes them
//! at playout time and conceals gaps.

use std::collections::{BTreeMap, VecDeque};

use samband_proto::Media;

use crate::CHUNK;
use crate::codec::Decoder;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayoutStats {
    /// Media records accepted into the buffer.
    pub accepted: u64,
    /// Records that arrived after their playout time, or twice.
    pub late: u64,
    /// Records that failed to decode.
    pub undecodable: u64,
    /// 20 ms units filled by concealment because a record was missing.
    pub concealed_units: u64,
    /// Times the stream arrived later than the buffer allowed for and
    /// playout was shifted back to follow it (the delay grew).
    pub resyncs: u64,
    /// Times nothing arrived for so long that playout stopped and rebuffered.
    pub underruns: u64,
}

struct Stored {
    mode: u8,
    frames: Vec<u8>,
    end: bool,
}

/// Units of nothing-buffered concealment before playout gives up and waits
/// to rebuffer (one second).
const MAX_DRY_UNITS: u32 = 50;

pub struct Playout {
    decoder: Decoder,
    /// Undecoded records by unwrapped timestamp (20 ms units).
    records: BTreeMap<u64, Stored>,
    /// Decoded audio ready to play.
    ready: VecDeque<i16>,
    /// Timestamp of the next record to decode; `None` while (re)buffering.
    next: Option<u64>,
    /// Units of silence left before playout starts.
    start_in: Option<u32>,
    delay_units: u32,
    /// Most recent unwrapped timestamp, reference for unwrapping.
    last_ts: Option<u64>,
    /// Consecutive units concealed with nothing at all buffered.
    dry_units: u32,
    stats: PlayoutStats,
}

impl Playout {
    /// `delay_ms` is how long the first record of a burst is held before
    /// playout starts; it is the tolerance for network jitter.
    pub fn new(delay_ms: u32) -> Self {
        Playout {
            decoder: Decoder::new(),
            records: BTreeMap::new(),
            ready: VecDeque::new(),
            next: None,
            start_in: None,
            delay_units: delay_ms.div_ceil(20),
            last_ts: None,
            dry_units: 0,
            stats: PlayoutStats::default(),
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        self.stats
    }

    /// Audio held: decoded samples plus the span of undecoded records up to
    /// the newest one.
    pub fn depth_ms(&self) -> u32 {
        let ready = self.ready.len() / (CHUNK / 20);
        let queued = match (self.next.or(self.records.keys().next().copied()), self.records.keys().last())
        {
            (Some(from), Some(&to)) if to >= from => (to - from + 1) as usize * 20,
            _ => 0,
        };
        (ready + queued) as u32
    }

    fn unwrap_ts(&mut self, ts: u16) -> u64 {
        let unwrapped = match self.last_ts {
            None => 1 << 32 | u64::from(ts),
            Some(last) => {
                let delta = ts.wrapping_sub(last as u16) as i16;
                last.wrapping_add_signed(i64::from(delta))
            }
        };
        self.last_ts = Some(self.last_ts.map_or(unwrapped, |l| l.max(unwrapped)));
        unwrapped
    }

    pub fn insert(&mut self, media: &Media) {
        let newest_before = self.last_ts;
        let ts = self.unwrap_ts(media.timestamp);
        if self.records.contains_key(&ts) {
            self.stats.late += 1;
            return;
        }
        if self.next.is_some_and(|next| ts < next) {
            // Past its playout time. If it is nevertheless the newest record
            // seen, the whole stream is running late (not this one record
            // overtaken by others): follow it rather than discard everything
            // from now on. Decoded audio not yet played stays in front of it.
            if newest_before.is_some_and(|newest| ts <= newest) || !self.records.is_empty() {
                self.stats.late += 1;
                return;
            }
            self.stats.resyncs += 1;
            self.next = Some(ts);
        }
        self.stats.accepted += 1;
        self.records
            .insert(ts, Stored { mode: media.mode, frames: media.frames.clone(), end: media.end });
        if self.next.is_none() && self.start_in.is_none() {
            self.start_in = Some(self.delay_units);
        }
    }

    /// Produce the next 20 ms of audio. Call once every 20 ms.
    pub fn pull(&mut self) -> Vec<i16> {
        if self.ready.len() < CHUNK {
            self.refill();
        }
        if self.ready.len() >= CHUNK {
            self.ready.drain(..CHUNK).collect()
        } else {
            vec![0; CHUNK]
        }
    }

    fn refill(&mut self) {
        let Some(next) = self.next else {
            // Buffering: count down the start delay once something arrived.
            match self.start_in {
                Some(0) => {
                    self.start_in = None;
                    self.next = self.records.keys().next().copied();
                    if self.next.is_some() {
                        self.refill();
                    }
                }
                Some(n) => self.start_in = Some(n - 1),
                None => {}
            }
            return;
        };
        if let Some(stored) = self.records.remove(&next) {
            match self.decoder.decode(stored.mode, &stored.frames) {
                Ok(pcm) => {
                    self.dry_units = 0;
                    self.next = Some(next + (pcm.len() / CHUNK) as u64);
                    self.ready.extend(pcm);
                    if stored.end && self.records.is_empty() {
                        // Talk burst over: rebuffer when the next one starts.
                        self.next = None;
                    }
                }
                Err(_) => {
                    self.stats.undecodable += 1;
                    self.conceal(next);
                }
            }
        } else if self.records.is_empty() && self.dry_units >= MAX_DRY_UNITS {
            // Nothing for a long time: stop, and rebuffer when the stream
            // comes back.
            self.stats.underruns += 1;
            self.dry_units = 0;
            self.next = None;
            self.ready.extend(self.decoder.conceal());
        } else {
            if self.records.is_empty() {
                self.dry_units += 1;
            }
            self.conceal(next);
        }
    }

    fn conceal(&mut self, at: u64) {
        self.stats.concealed_units += 1;
        self.ready.extend(self.decoder.conceal());
        self.next = Some(at + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PROFILES, Packetizer};

    fn speechlike(n: usize, offset: usize) -> Vec<i16> {
        (offset..offset + n)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                let envelope = 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 3.0 * t).sin();
                let voice = (2.0 * std::f64::consts::PI * 140.0 * t).sin()
                    + 0.5 * (2.0 * std::f64::consts::PI * 700.0 * t).sin()
                    + 0.3 * (2.0 * std::f64::consts::PI * 1800.0 * t).sin();
                (6000.0 * envelope * voice) as i16
            })
            .collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt()
    }

    /// Encode two seconds on every profile, play it back, expect audio out.
    #[test]
    fn every_profile_round_trips() {
        for profile in PROFILES {
            let mut tx = Packetizer::new(profile).unwrap();
            let mut rx = Playout::new(40);
            let mut out = Vec::new();
            let mut sizes = Vec::new();
            for unit in 0..100 {
                if let Some(m) = tx.push(&speechlike(CHUNK, unit * CHUNK)).unwrap() {
                    sizes.push(m.frames.len());
                    rx.insert(&m);
                }
                out.extend(rx.pull());
            }
            let expected = (profile.codec_bitrate() * profile.packet_ms).div_ceil(8000) as usize;
            assert!(sizes.iter().all(|&s| s == expected), "{}: sizes {sizes:?}", profile.name);
            assert_eq!(out.len(), 100 * CHUNK);
            // Vocoders reproduce this synthetic signal poorly (it is not speech),
            // so only check that something clearly above silence comes out.
            assert!(rms(&out[48_000..]) > 100.0, "{}: silent output", profile.name);
            assert_eq!(rx.stats().concealed_units, 0, "{}", profile.name);
            assert_eq!(rx.stats().late, 0, "{}", profile.name);
        }
    }

    #[test]
    fn loss_reordering_and_duplicates() {
        let profile = &PROFILES[2]; // 160 ms packets
        let mut tx = Packetizer::new(profile).unwrap();
        let mut records = Vec::new();
        for unit in 0..200 {
            records.extend(tx.push(&speechlike(CHUNK, unit * CHUNK)).unwrap());
        }
        assert_eq!(records.len(), 25);
        assert!(records[0].start && !records[1].start);

        let mut rx = Playout::new(200);
        // Deliver in order except: 5 lost, 9 and 10 swapped, 12 duplicated.
        let order = [0, 1, 2, 3, 4, 6, 7, 8, 10, 9, 11, 12, 12, 13, 14];
        let mut out = Vec::new();
        for &i in &order {
            rx.insert(&records[i]);
            for _ in 0..8 {
                out.extend(rx.pull());
            }
        }
        let stats = rx.stats();
        assert_eq!(stats.accepted, 14);
        assert_eq!(stats.late, 1, "the duplicate");
        assert_eq!(stats.concealed_units, 8, "one lost 160 ms packet");
        assert_eq!(stats.underruns, 0);
    }

    #[test]
    fn stops_after_a_long_gap_and_rebuffers() {
        fn feed(tx: &mut Packetizer, rx: &mut Playout, units: usize) {
            for unit in 0..units {
                if let Some(m) = tx.push(&speechlike(CHUNK, unit * CHUNK)).unwrap() {
                    rx.insert(&m);
                }
                rx.pull();
            }
        }
        let mut tx = Packetizer::new(&PROFILES[2]).unwrap();
        let mut rx = Playout::new(60);
        feed(&mut tx, &mut rx, 40);
        for _ in 0..100 {
            tx.idle();
            rx.pull();
        }
        assert_eq!(rx.stats().underruns, 1);
        assert_eq!(rx.stats().concealed_units, u64::from(MAX_DRY_UNITS));
        feed(&mut tx, &mut rx, 40);
        let stats = rx.stats();
        assert_eq!((stats.underruns, stats.late, stats.resyncs), (1, 0, 0));
    }

    #[test]
    fn follows_a_stream_that_starts_running_late() {
        let profile = &PROFILES[2]; // 160 ms packets
        let mut tx = Packetizer::new(profile).unwrap();
        let mut records = Vec::new();
        for unit in 0..80 {
            records.extend(tx.push(&speechlike(CHUNK, unit * CHUNK)).unwrap());
        }
        let mut rx = Playout::new(40);
        for (i, record) in records.iter().enumerate() {
            // From the fourth packet on, everything arrives 100 ms later.
            if i == 3 {
                for _ in 0..5 {
                    rx.pull();
                }
            }
            rx.insert(record);
            for _ in 0..8 {
                rx.pull();
            }
        }
        let stats = rx.stats();
        assert_eq!(stats.late, 0, "no packet may be thrown away for a one-off delay increase");
        assert_eq!(stats.resyncs, 1);
        assert_eq!(stats.accepted, 10);
    }

    #[test]
    fn timestamps_unwrap() {
        let mut rx = Playout::new(0);
        let a = rx.unwrap_ts(0xfffe);
        assert_eq!(rx.unwrap_ts(0x0003), a + 5);
        assert_eq!(rx.unwrap_ts(0xffff), a + 1);
    }
}
