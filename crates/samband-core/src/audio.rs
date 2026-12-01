//! Audio endpoints the engine reads from and writes to. All audio is 48 kHz
//! mono `i16` in 20 ms chunks of [`samband_media::CHUNK`] samples.

pub enum SourceRead {
    /// The chunk was filled.
    Chunk,
    /// Nothing to send right now (muted, not talking, device not ready).
    Pending,
    /// The source is finished for good; the engine ends the call.
    End,
}

/// Where outgoing audio comes from (microphone, file). Called once every
/// 20 ms from the engine and must not block.
pub trait AudioSource: Send {
    fn read(&mut self, chunk: &mut [i16]) -> SourceRead;
}

/// Where incoming audio goes (speaker, file). Called once every 20 ms while
/// a call is up and must not block.
pub trait AudioSink: Send {
    fn write(&mut self, chunk: &[i16]);
}
