//! Microphone and speaker through cpal (ALSA/PipeWire on Linux, CoreAudio on
//! macOS).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig, SupportedStreamConfig, SupportedStreamConfigRange};
use samband_core::audio::{AudioSink, AudioSource, SourceRead};
use samband_media::{CHUNK, SAMPLE_RATE};

/// Most audio either queue may hold (200 ms). The device clock and the
/// engine's 20 ms timer drift apart slowly; when a queue fills, the oldest
/// audio is dropped so latency stays bounded.
const MAX_QUEUED: usize = CHUNK * 10;

type Queue = Arc<Mutex<VecDeque<i16>>>;

fn push_bounded(queue: &Queue, samples: impl Iterator<Item = i16>) {
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    q.extend(samples);
    let excess = q.len().saturating_sub(MAX_QUEUED);
    q.drain(..excess);
}

/// Keeps the device streams alive. Drop it to stop audio. Not `Send`: keep
/// it on the thread that opened it.
pub struct LiveAudio {
    _streams: Vec<cpal::Stream>,
}

pub struct Microphone {
    queue: Queue,
    primed: bool,
    wanted: Option<Arc<AtomicBool>>,
}

pub struct Speaker {
    queue: Queue,
    wanted: Option<Arc<AtomicBool>>,
}

/// Devices that are opened only once audio is actually asked for, so the
/// microphone is not live while merely standing by for a call.
///
/// The engine gets the [`Microphone`] and [`Speaker`] ends; the thread that
/// owns this value calls [`poll`](Self::poll) regularly.
pub struct LazyAudio {
    wanted: Arc<AtomicBool>,
    microphone: Queue,
    speaker: Queue,
    live: Option<LiveAudio>,
    failed: bool,
}

pub fn lazy() -> (LazyAudio, Microphone, Speaker) {
    let wanted = Arc::new(AtomicBool::new(false));
    let (microphone, speaker) = (Queue::default(), Queue::default());
    (
        LazyAudio {
            wanted: wanted.clone(),
            microphone: microphone.clone(),
            speaker: speaker.clone(),
            live: None,
            failed: false,
        },
        Microphone { queue: microphone, primed: false, wanted: Some(wanted.clone()) },
        Speaker { queue: speaker, wanted: Some(wanted) },
    )
}

impl LazyAudio {
    /// Open the devices if audio has been asked for. An error is returned
    /// once; after that the call carries on without sound.
    pub fn poll(&mut self) -> Result<(), String> {
        if self.live.is_some() || self.failed || !self.wanted.load(Ordering::Relaxed) {
            return Ok(());
        }
        let host = cpal::default_host();
        let streams = capture_stream(&host, self.microphone.clone())
            .and_then(|input| Ok(vec![input, playback_stream(&host, self.speaker.clone())?]));
        match streams {
            Ok(streams) => {
                self.live = Some(LiveAudio { _streams: streams });
                Ok(())
            }
            Err(e) => {
                self.failed = true;
                Err(e)
            }
        }
    }
}

impl AudioSource for Microphone {
    fn read(&mut self, chunk: &mut [i16]) -> SourceRead {
        if let Some(wanted) = &self.wanted {
            wanted.store(true, Ordering::Relaxed);
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // Start with a small cushion so timer jitter does not cause gaps.
        if !self.primed && q.len() < CHUNK * 2 {
            return SourceRead::Pending;
        }
        self.primed = true;
        let n = q.len().min(chunk.len());
        for (slot, sample) in chunk.iter_mut().zip(q.drain(..n)) {
            *slot = sample;
        }
        chunk[n..].fill(0);
        SourceRead::Chunk
    }
}

impl AudioSink for Speaker {
    fn write(&mut self, chunk: &[i16]) {
        if let Some(wanted) = &self.wanted {
            wanted.store(true, Ordering::Relaxed);
        }
        push_bounded(&self.queue, chunk.iter().copied());
    }
}

/// Human-readable names of the default devices, for a `devices` listing.
pub fn default_devices() -> (Option<String>, Option<String>) {
    let host = cpal::default_host();
    let name = |d: Option<cpal::Device>| d.and_then(|d| d.id().ok()).map(|id| id.to_string());
    (name(host.default_input_device()), name(host.default_output_device()))
}

/// Pick a 48 kHz configuration, preferring formats we convert cheaply and
/// the fewest channels.
fn choose(configs: impl Iterator<Item = SupportedStreamConfigRange>) -> Option<SupportedStreamConfig> {
    configs
        .filter(|c| matches!(c.sample_format(), SampleFormat::I16 | SampleFormat::F32))
        .filter(|c| (c.min_sample_rate()..=c.max_sample_rate()).contains(&SAMPLE_RATE))
        .min_by_key(|c| (c.channels(), c.sample_format() != SampleFormat::I16))
        .and_then(|c| c.try_with_sample_rate(SAMPLE_RATE))
}

fn report(err: cpal::Error) {
    eprintln!("audio: {err}");
}

fn f32_to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn capture_stream(host: &cpal::Host, queue: Queue) -> Result<cpal::Stream, String> {
    let device = host.default_input_device().ok_or("no default input device")?;
    let supported = choose(device.supported_input_configs().map_err(|e| e.to_string())?)
        .ok_or("the input device offers no 48 kHz 16-bit or float format")?;
    let channels = usize::from(supported.channels());
    let config: StreamConfig = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _: &cpal::InputCallbackInfo| {
                push_bounded(&queue, data.chunks_exact(channels).map(|f| {
                    (f.iter().map(|&s| i32::from(s)).sum::<i32>() / channels as i32) as i16
                }));
            },
            report,
            None,
        ),
        _ => device.build_input_stream(
            config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                push_bounded(&queue, data.chunks_exact(channels).map(|f| {
                    f32_to_i16(f.iter().sum::<f32>() / channels as f32)
                }));
            },
            report,
            None,
        ),
    }
    .map_err(|e| format!("opening the microphone: {e}"))?;
    stream.play().map_err(|e| format!("starting the microphone: {e}"))?;
    Ok(stream)
}

fn playback_stream(host: &cpal::Host, queue: Queue) -> Result<cpal::Stream, String> {
    let device = host.default_output_device().ok_or("no default output device")?;
    let supported = choose(device.supported_output_configs().map_err(|e| e.to_string())?)
        .ok_or("the output device offers no 48 kHz 16-bit or float format")?;
    let channels = usize::from(supported.channels());
    let config: StreamConfig = supported.config();
    // The same mono sample goes to every channel; silence on underrun.
    let stream = match supported.sample_format() {
        SampleFormat::I16 => device.build_output_stream(
            config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                for frame in data.chunks_exact_mut(channels) {
                    frame.fill(q.pop_front().unwrap_or(0));
                }
            },
            report,
            None,
        ),
        _ => device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                for frame in data.chunks_exact_mut(channels) {
                    frame.fill(f32::from(q.pop_front().unwrap_or(0)) / 32768.0);
                }
            },
            report,
            None,
        ),
    }
    .map_err(|e| format!("opening the speaker: {e}"))?;
    stream.play().map_err(|e| format!("starting the speaker: {e}"))?;
    Ok(stream)
}

/// Open the default microphone and/or speaker at 48 kHz right away.
pub fn open(
    capture: bool,
    playback: bool,
) -> Result<(LiveAudio, Option<Microphone>, Option<Speaker>), String> {
    let host = cpal::default_host();
    let mut streams = Vec::new();
    let microphone = if capture {
        let queue = Queue::default();
        streams.push(capture_stream(&host, queue.clone())?);
        Some(Microphone { queue, primed: false, wanted: None })
    } else {
        None
    };
    let speaker = if playback {
        let queue = Queue::default();
        streams.push(playback_stream(&host, queue.clone())?);
        Some(Speaker { queue, wanted: None })
    } else {
        None
    };
    Ok((LiveAudio { _streams: streams }, microphone, speaker))
}
