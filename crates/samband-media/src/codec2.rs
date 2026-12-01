//! Minimal safe wrapper over the system libcodec2.

use std::ffi::{c_int, c_short, c_uchar};

use crate::{Error, Result};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn codec2_create(mode: c_int) -> *mut Raw;
    fn codec2_destroy(state: *mut Raw);
    fn codec2_encode(state: *mut Raw, bytes: *mut c_uchar, speech_in: *mut c_short);
    fn codec2_decode(state: *mut Raw, speech_out: *mut c_short, bytes: *const c_uchar);
    fn codec2_samples_per_frame(state: *mut Raw) -> c_int;
    fn codec2_bits_per_frame(state: *mut Raw) -> c_int;
}

/// One Codec2 encoder/decoder state at 8 kHz.
pub struct Codec2 {
    raw: *mut Raw,
    samples: usize,
    bits: usize,
}

// The state is plain heap data with no thread affinity.
unsafe impl Send for Codec2 {}

impl Codec2 {
    /// `bitrate` is the nominal rate in the mode name (3200 ... 700).
    pub fn new(bitrate: u32) -> Result<Self> {
        let mode = match bitrate {
            3200 => 0,
            2400 => 1,
            1600 => 2,
            1400 => 3,
            1300 => 4,
            1200 => 5,
            700 => 8,
            _ => return Err(Error::Codec2("unknown bitrate")),
        };
        // SAFETY: plain constructor; null is checked below.
        let raw = unsafe { codec2_create(mode) };
        if raw.is_null() {
            return Err(Error::Codec2("mode not available in this libcodec2 build"));
        }
        // SAFETY: `raw` is a valid state.
        let (samples, bits) =
            unsafe { (codec2_samples_per_frame(raw) as usize, codec2_bits_per_frame(raw) as usize) };
        Ok(Codec2 { raw, samples, bits })
    }

    /// 8 kHz samples per frame.
    pub fn samples_per_frame(&self) -> usize {
        self.samples
    }

    pub fn bits_per_frame(&self) -> usize {
        self.bits
    }

    pub fn bytes_per_frame(&self) -> usize {
        self.bits.div_ceil(8)
    }

    /// Encode exactly one frame of speech into `bytes_per_frame()` bytes.
    pub fn encode(&mut self, speech: &[i16]) -> Vec<u8> {
        assert_eq!(speech.len(), self.samples);
        let mut out = vec![0u8; self.bytes_per_frame()];
        // libcodec2 takes a non-const pointer but does not write to the input.
        let mut input = speech.to_vec();
        // SAFETY: both buffers have the sizes the library expects for this mode.
        unsafe { codec2_encode(self.raw, out.as_mut_ptr(), input.as_mut_ptr()) };
        out
    }

    /// Decode exactly one frame into `samples_per_frame()` samples.
    pub fn decode(&mut self, frame: &[u8]) -> Vec<i16> {
        assert_eq!(frame.len(), self.bytes_per_frame());
        let mut out = vec![0i16; self.samples];
        // SAFETY: both buffers have the sizes the library expects for this mode.
        unsafe { codec2_decode(self.raw, out.as_mut_ptr(), frame.as_ptr()) };
        out
    }
}

impl Drop for Codec2 {
    fn drop(&mut self) {
        // SAFETY: created by codec2_create and destroyed once.
        unsafe { codec2_destroy(self.raw) };
    }
}
