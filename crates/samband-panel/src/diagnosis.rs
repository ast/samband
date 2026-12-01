//! Turns the measurements into one plain-language verdict: the most
//! important thing the operator should know right now.

use samband_core::{EndReason, PacketMark, Role, Stats};

use crate::{Link, Panel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Severity {
    /// Nothing to do.
    #[default]
    Nominal,
    /// Worth knowing; the call works.
    Notice,
    /// Quality is suffering.
    Warning,
    /// The call does not work.
    Fault,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diagnosis {
    pub severity: Severity,
    pub text: String,
}

fn say(severity: Severity, text: impl Into<String>) -> Diagnosis {
    Diagnosis { severity, text: text.into() }
}

pub(crate) fn diagnose(panel: &Panel, prev: Option<&Stats>) -> Diagnosis {
    use Severity::*;
    match &panel.link {
        Link::Idle => return say(Notice, "Not configured: enter the contact's key under Setup."),
        Link::Registering => return say(Notice, "Contacting the relay. No answer yet."),
        Link::Standby => return say(Nominal, "Standing by for a call."),
        Link::Calling { attempt } if *attempt <= 1 => {
            return say(Notice, "Calling: handshake sent, waiting for the answer.");
        }
        Link::Calling { attempt } => {
            return say(
                Warning,
                format!(
                    "No answer to {} handshakes. Wrong address, key or call-in code, peer offline, or the path drops UDP.",
                    attempt - 1
                ),
            );
        }
        Link::Ringing => return say(Notice, "Incoming call from the authenticated contact. Press Answer to accept."),
        Link::Secure => {
            return say(Nominal, match panel.role {
                Role::Caller => "Secure session up. Waiting for the peer to answer.",
                Role::Listener => "Secure session up.",
            });
        }
        Link::Ended(reason) => {
            return match reason {
                EndReason::LocalHangup | EndReason::RemoteHangup => say(Nominal, "Call ended normally."),
                EndReason::Timeout => say(Fault, "Call lost: nothing authentic received for 15 s."),
                EndReason::NoAnswer => say(
                    Fault,
                    "No answer. Wrong address, key or call-in code, peer or relay offline, or the path drops UDP.",
                ),
                EndReason::Unavailable => say(Fault, "The peer is not registered at the relay."),
            };
        }
        Link::Failed(error) => return say(Fault, format!("Cannot start: {error}.")),
        Link::InCall => {}
    }

    let Some(stats) = &panel.stats else { return say(Nominal, "Call up.") };
    let grew = |now: u64, before: fn(&Stats) -> u64| prev.is_some_and(|p| now > before(p));
    let loss = panel.loss.last().unwrap_or(0.0);
    let peer_loss = panel.peer_loss.last().unwrap_or(0.0);

    // Ordered by how much the operator needs to know it.
    if grew(stats.auth_failures, |s| s.auth_failures) {
        return say(
            Fault,
            "Packets are failing authentication: corrupted in transit, or someone is injecting traffic.",
        );
    }
    let silent_slots = panel.strip.iter().rev().take_while(|m| **m == PacketMark::Lost).count();
    if silent_slots >= 5 {
        return say(Fault, "Nothing is arriving from the peer. The downlink is down or blocked.");
    }
    if loss >= 20.0 {
        return say(Warning, format!("Losing {loss:.0}% of incoming packets. Ask the peer to use a lower profile."));
    }
    if peer_loss >= 20.0 {
        return say(
            Warning,
            format!("The peer loses {peer_loss:.0}% of what we send. Our uplink is overloaded: lower the profile."),
        );
    }
    if panel.mic.clipped {
        return say(Warning, "Microphone is clipping. Lower the input gain or back off the microphone.");
    }
    if grew(stats.playout.underruns, |s| s.playout.underruns) || grew(stats.playout.resyncs, |s| s.playout.resyncs) {
        return say(Warning, "Incoming audio arrives in bursts later than the buffer allows: delay is varying on the path.");
    }
    if loss >= 5.0 {
        return say(Notice, format!("Losing {loss:.0}% of incoming packets; gaps are being concealed."));
    }
    if peer_loss >= 5.0 {
        return say(Notice, format!("The peer loses {peer_loss:.0}% of what we send."));
    }
    if grew(stats.replays, |s| s.replays) {
        return say(Notice, "Duplicate packets are arriving (path duplication or a replay attempt); they are discarded.");
    }
    if let Some(rtt) = stats.rtt_ms
        && rtt >= 800.0
        && stats.duplex
    {
        return say(Notice, format!("Round trip is {:.1} s. Conversation will be awkward: consider push-to-talk.", rtt / 1000.0));
    }
    if stats.transmitting && panel.mic.db < -45.0 {
        return say(Notice, "Transmitting, but the microphone level is very low.");
    }
    say(Nominal, "Link nominal.")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use samband_core::{Event, PlayoutStats, Report, Route};

    use super::*;

    fn stats() -> Stats {
        Stats {
            elapsed: Duration::from_secs(5),
            profile: "p0",
            tx_bps: 1760,
            rx_bps: 1760,
            tx_packets: 10,
            rx_packets: 10,
            rx_loss_percent: 0.0,
            jitter_ms: 2.0,
            rtt_ms: Some(40.0),
            buffer_ms: 400,
            playout: PlayoutStats::default(),
            auth_failures: 0,
            replays: 0,
            remote: None,
            mic_dbfs: Some(-12.0),
            speaker_dbfs: Some(-15.0),
            duplex: true,
            tfs: false,
            auto_rate: false,
            transmitting: true,
            receiving: true,
            rx_marks: vec![PacketMark::Received; 3],
        }
    }

    fn in_call() -> Panel {
        let mut panel = Panel::new(Duration::from_millis(200));
        panel.begin(Role::Caller, Route::Direct { remote: None }, [1; 32], true);
        panel.apply(&Event::Accepted);
        panel.apply(&Event::Stats(stats()));
        panel
    }

    #[test]
    fn nominal_call() {
        let panel = in_call();
        assert_eq!(panel.diagnosis, say(Severity::Nominal, "Link nominal."));
    }

    #[test]
    fn authentication_failures_outrank_everything() {
        let mut panel = in_call();
        let mut s = stats();
        s.auth_failures = 3;
        s.rx_marks = vec![PacketMark::Lost; 40];
        panel.apply(&Event::Stats(s.clone()));
        assert_eq!(panel.diagnosis.severity, Severity::Fault);
        assert!(panel.diagnosis.text.contains("authentication"));
        // Once the counter stops growing the verdict moves on.
        s.rx_marks = vec![PacketMark::Received; 60];
        panel.apply(&Event::Stats(s));
        assert_eq!(panel.diagnosis.text, "Link nominal.");
    }

    #[test]
    fn downlink_and_uplink_loss_are_told_apart() {
        let mut panel = in_call();
        let mut s = stats();
        s.rx_marks = [PacketMark::Lost, PacketMark::Received, PacketMark::Received].repeat(10);
        panel.apply(&Event::Stats(s));
        assert!(panel.diagnosis.text.contains("incoming"), "{}", panel.diagnosis.text);
        assert_eq!(panel.diagnosis.severity, Severity::Warning);

        let mut panel = in_call();
        let mut s = stats();
        s.remote = Some(Report { expected: 100, received: 70, jitter_ms: 0, buffer_ms: 0 });
        panel.apply(&Event::Stats(s));
        assert!(panel.diagnosis.text.contains("uplink"), "{}", panel.diagnosis.text);
    }

    #[test]
    fn dead_downlink_is_a_fault() {
        let mut panel = in_call();
        let mut s = stats();
        s.rx_marks = vec![PacketMark::Lost; 6];
        panel.apply(&Event::Stats(s));
        assert_eq!(panel.diagnosis.severity, Severity::Fault);
    }

    #[test]
    fn clipping_and_long_round_trip() {
        let mut panel = in_call();
        let mut s = stats();
        s.mic_dbfs = Some(0.0);
        panel.apply(&Event::Stats(s));
        assert!(panel.diagnosis.text.contains("clipping"));

        let mut panel = in_call();
        let mut s = stats();
        s.rtt_ms = Some(1500.0);
        panel.apply(&Event::Stats(s));
        assert!(panel.diagnosis.text.contains("push-to-talk"));
    }

    #[test]
    fn states_before_and_after_a_call() {
        let mut panel = Panel::new(Duration::from_millis(200));
        assert_eq!(panel.diagnosis.severity, Severity::Nominal); // default, before begin()
        panel.begin(Role::Caller, Route::Direct { remote: None }, [1; 32], false);
        panel.apply(&Event::HandshakeSent { attempt: 3 });
        assert_eq!(panel.diagnosis.severity, Severity::Warning);
        panel.ended(EndReason::NoAnswer);
        assert_eq!(panel.diagnosis.severity, Severity::Fault);
    }
}
