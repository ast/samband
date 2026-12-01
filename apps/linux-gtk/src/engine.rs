//! Runs one listen or call on its own thread and reports back to the window.

use std::sync::mpsc;
use std::time::Duration;

use samband_core::{CallConfig, Command, EndReason, Event};
use tokio::sync::mpsc as tokio_mpsc;

/// How often the engine thread looks at the audio devices; also the
/// window's refresh interval.
pub const UI_TICK: Duration = Duration::from_millis(50);

/// What the engine thread reports to the window.
pub enum Message {
    Event(Event),
    AudioError(String),
    Ended(Result<EndReason, String>),
}

pub struct Engine {
    pub commands: tokio_mpsc::UnboundedSender<Command>,
    pub messages: mpsc::Receiver<Message>,
}

/// Run one listen or call on its own thread, with audio devices that open
/// only when the call is up.
pub fn spawn_engine(cfg: CallConfig) -> Engine {
    let (command_tx, command_rx) = tokio_mpsc::unbounded_channel();
    let (message_tx, message_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(e) => {
                let _ = message_tx.send(Message::Ended(Err(e.to_string())));
                return;
            }
        };
        // The device streams are not `Send`, so they live and die here.
        let (mut audio, microphone, speaker) = samband_platform::audio::lazy();
        runtime.block_on(async {
            let (event_tx, mut event_rx) = tokio_mpsc::unbounded_channel();
            let call = samband_core::run(cfg, Some(Box::new(microphone)), Some(Box::new(speaker)), event_tx, command_rx);
            tokio::pin!(call);
            let mut poll = tokio::time::interval(UI_TICK);
            let result = loop {
                tokio::select! {
                    result = &mut call => break result,
                    Some(event) = event_rx.recv() => { let _ = message_tx.send(Message::Event(event)); }
                    _ = poll.tick() => {
                        if let Err(e) = audio.poll() {
                            let _ = message_tx.send(Message::AudioError(e));
                        }
                    }
                }
            };
            while let Ok(event) = event_rx.try_recv() {
                let _ = message_tx.send(Message::Event(event));
            }
            let _ = message_tx.send(Message::Ended(result.map_err(|e| e.to_string())));
        });
    });
    Engine { commands: command_tx, messages: message_rx }
}

