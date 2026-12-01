//! Turns a stream of 20 ms audio chunks into media records.

use samband_proto::Media;

use crate::codec::Encoder;
use crate::profile::Profile;
use crate::{CHUNK, Result};

pub struct Packetizer {
    profile: &'static Profile,
    encoder: Encoder,
    pending: Vec<i16>,
    /// Media clock in 20 ms units; advances for sent and idle chunks alike.
    clock: u16,
    /// Clock value of the first pending chunk.
    pending_start: u16,
    in_burst: bool,
}

impl Packetizer {
    pub fn new(profile: &'static Profile) -> Result<Self> {
        Ok(Packetizer {
            profile,
            encoder: Encoder::new(profile)?,
            pending: Vec::new(),
            clock: 0,
            pending_start: 0,
            in_burst: false,
        })
    }

    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    /// Add one 20 ms chunk. Returns a record when a packet's worth is ready.
    pub fn push(&mut self, chunk: &[i16]) -> Result<Option<Media>> {
        assert_eq!(chunk.len(), CHUNK);
        if self.pending.is_empty() {
            self.pending_start = self.clock;
        }
        self.pending.extend_from_slice(chunk);
        self.clock = self.clock.wrapping_add(1);
        if self.pending.len() < self.profile.packet_units() * CHUNK {
            return Ok(None);
        }
        self.emit(false).map(Some)
    }

    /// Let 20 ms pass without audio (not transmitting).
    pub fn idle(&mut self) {
        self.clock = self.clock.wrapping_add(1);
    }

    /// End the talk burst: whatever is pending is sent as a short packet
    /// (completed with silence to a whole codec frame) with the end flag set.
    pub fn finish(&mut self) -> Result<Option<Media>> {
        if self.pending.is_empty() {
            self.in_burst = false;
            return Ok(None);
        }
        let frame = self.encoder.frame_units() * CHUNK;
        let padded = self.pending.len().div_ceil(frame) * frame;
        // The padding occupies media time too.
        self.clock = self.clock.wrapping_add(((padded - self.pending.len()) / CHUNK) as u16);
        self.pending.resize(padded, 0);
        let record = self.emit(true)?;
        self.in_burst = false;
        Ok(Some(record))
    }

    /// Change profile. Audio pending under the old profile is returned as a
    /// short packet; the media clock carries on.
    pub fn set_profile(&mut self, profile: &'static Profile) -> Result<Option<Media>> {
        let encoder = Encoder::new(profile)?;
        let flushed = if self.pending.is_empty() {
            None
        } else {
            let in_burst = self.in_burst;
            let record = self.finish()?.map(|mut m| {
                m.end = false;
                m
            });
            self.in_burst = in_burst;
            record
        };
        self.profile = profile;
        self.encoder = encoder;
        Ok(flushed)
    }

    fn emit(&mut self, end: bool) -> Result<Media> {
        let frames = self.encoder.encode(&self.pending)?;
        self.pending.clear();
        let start = !self.in_burst;
        self.in_burst = true;
        Ok(Media { start, end, mode: self.profile.mode, timestamp: self.pending_start, frames })
    }
}
