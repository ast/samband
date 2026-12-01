//! The widgets that show the panel's state, and the regular refresh that
//! writes to them.

use gtk::prelude::*;
use samband_panel::{Link, METER_FLOOR_DB, Series, Severity, fingerprint};

use crate::app::App;
use crate::draw;
use crate::widgets::set_tone;

/// Widgets the regular refresh writes to.
pub struct Ui {
    pub state: gtk::Label,
    pub peer: gtk::Label,
    pub route: gtk::Label,
    pub cipher: gtk::Label,
    pub clock: gtk::Label,
    pub mode: gtk::Label,
    pub sending: gtk::Label,
    pub receiving: gtk::Label,
    pub mic_bar: gtk::LevelBar,
    pub mic_value: gtk::Label,
    pub speaker_bar: gtk::LevelBar,
    pub speaker_value: gtk::Label,
    pub tiles: [gtk::Label; 8],
    pub counters: [gtk::Label; 6],
    pub log: gtk::Label,
    pub verdict_icon: gtk::Image,
    pub verdict: gtk::Label,
    pub strip: gtk::DrawingArea,
    pub graphs: gtk::DrawingArea,
    pub call: gtk::Button,
    pub answer: gtk::Button,
    pub hangup: gtk::Button,
    pub talk: gtk::Button,
}

impl Ui {
    pub fn refresh(&self, app: &App) {
        let panel = &app.panel;
        let link = &panel.link;
        let in_call = *link == Link::InCall;
        let stats = panel.stats.as_ref().filter(|_| in_call);

        // State, flashing gently while something is expected of someone.
        let (name, tone, flashing) = match link {
            Link::Idle => ("No link", None, false),
            Link::Registering => ("Registering", Some("warning"), true),
            Link::Standby => ("Standby", None, false),
            Link::Calling { .. } => ("Calling", Some("warning"), true),
            Link::Secure | Link::InCall => ("Secure", Some("success"), false),
            Link::Ringing => ("Incoming call", Some("warning"), true),
            Link::Ended(_) => ("Ended", None, false),
            Link::Failed(_) => ("Fault", Some("error"), false),
        };
        self.state.set_text(name);
        set_tone(&self.state, tone);
        let dimmed = flashing && (app.started.elapsed().as_millis() / 500).is_multiple_of(2);
        self.state.set_opacity(if dimmed { 0.35 } else { 1.0 });

        let authenticated = link.is_secure();
        self.peer.set_text(&match panel.peer {
            None if panel.role == samband_core::Role::Listener => "any paired contact".to_string(),
            None => "none selected".to_string(),
            Some(key) => {
                let contact = app.contact_by_key(&key);
                let name = contact.map_or("unknown", |c| c.name.as_str());
                let trust = match contact.map(|c| c.secret().is_some()) {
                    Some(true) => "paired with secret",
                    _ => "key only, no pairing secret",
                };
                let proof = if authenticated { "authenticated" } else { "not yet authenticated" };
                format!("{name}   {}   ({trust}; {proof})", fingerprint(&key))
            }
        });
        set_tone(&self.peer, authenticated.then_some("success"));
        let session = panel.session_id.map_or(String::new(), |id| format!("   session {}", hex::encode(id)));
        self.route.set_text(&format!("{}{session}", if panel.route.is_empty() { "–" } else { &panel.route }));
        self.cipher.set_opacity(if authenticated { 1.0 } else { 0.55 });

        self.clock.set_text(&stats.map_or("–".to_string(), |s| {
            let t = s.elapsed.as_secs();
            format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
        }));
        self.mode.set_text(&stats.map_or(String::new(), |s| {
            format!(
                "{}{}",
                if s.duplex { "Duplex" } else { "Push-to-talk" },
                if s.tfs { " · constant rate" } else { "" }
            )
        }));
        self.sending.set_opacity(if stats.is_some_and(|s| s.transmitting) { 1.0 } else { 0.25 });
        self.receiving.set_opacity(if stats.is_some_and(|s| s.receiving) { 1.0 } else { 0.25 });

        for (bar, value, meter) in
            [(&self.mic_bar, &self.mic_value, &panel.mic), (&self.speaker_bar, &self.speaker_value, &panel.speaker)]
        {
            bar.set_value(f64::from(meter.db - METER_FLOOR_DB));
            let silent = meter.db <= METER_FLOOR_DB;
            value.set_text(&if silent { "–".to_string() } else { format!("{:.0} dBFS", meter.db) });
            set_tone(value, meter.clipped.then_some("error"));
        }

        let figure = |series: &Series, digits: usize, unit: &str| {
            series.last().filter(|_| in_call).map_or("–".to_string(), |v| format!("{v:.digits$} {unit}"))
        };
        let loss_tone = |series: &Series| match series.last().filter(|_| in_call) {
            Some(v) if v >= 20.0 => Some("error"),
            Some(v) if v >= 5.0 => Some("warning"),
            _ => None,
        };
        let texts = [
            figure(&panel.tx_kbps, 2, "kbit/s"),
            figure(&panel.rx_kbps, 2, "kbit/s"),
            figure(&panel.loss, 0, "%"),
            figure(&panel.peer_loss, 0, "%"),
            stats.map_or("–".to_string(), |s| {
                format!("{}{}", s.profile.to_uppercase(), if s.auto_rate { " auto" } else { "" })
            }),
            stats.and_then(|s| s.rtt_ms).map_or("–".to_string(), |v| format!("{v:.0} ms")),
            figure(&panel.jitter_ms, 0, "ms"),
            figure(&panel.buffer_ms, 0, "ms"),
        ];
        for (tile, text) in self.tiles.iter().zip(texts) {
            tile.set_text(&text);
        }
        set_tone(&self.tiles[2], loss_tone(&panel.loss));
        set_tone(&self.tiles[3], loss_tone(&panel.peer_loss));

        let s = panel.stats.as_ref();
        let counts = [
            (s.map_or(0, |s| s.auth_failures), Some("error")),
            (s.map_or(0, |s| s.replays), Some("warning")),
            (s.map_or(0, |s| s.playout.concealed_units), None),
            (s.map_or(0, |s| s.playout.late), None),
            (s.map_or(0, |s| s.playout.resyncs), None),
            (s.map_or(0, |s| s.playout.underruns), None),
        ];
        for (counter, (count, alarm)) in self.counters.iter().zip(counts) {
            counter.set_text(&count.to_string());
            set_tone(counter, alarm.filter(|_| count > 0));
        }

        let recent = panel.log.len().saturating_sub(4);
        let lines: Vec<String> =
            panel.log[recent..].iter().map(|(at, text)| format!("{:7.2} s   {text}", at.as_secs_f32())).collect();
        self.log.set_text(&lines.join("\n"));

        let (icon, tone) = match panel.diagnosis.severity {
            Severity::Nominal => ("emblem-ok-symbolic", Some("success")),
            Severity::Notice => ("dialog-information-symbolic", None),
            Severity::Warning => ("dialog-warning-symbolic", Some("warning")),
            Severity::Fault => ("dialog-error-symbolic", Some("error")),
        };
        self.verdict_icon.set_icon_name(Some(icon));
        set_tone(&self.verdict_icon, tone);
        self.verdict.set_text(&panel.diagnosis.text);

        self.call.set_sensitive(
            app.selected_callable()
                && matches!(link, Link::Idle | Link::Standby | Link::Registering | Link::Ended(_) | Link::Failed(_)),
        );
        self.answer.set_sensitive(*link == Link::Ringing);
        self.hangup.set_sensitive(matches!(link, Link::Calling { .. } | Link::Secure | Link::Ringing | Link::InCall));
        self.talk.set_sensitive(in_call && !app.station().duplex);
        self.strip.queue_draw();
        self.graphs.queue_draw();
    }
}

pub fn theme_of(widget: &gtk::DrawingArea) -> draw::Theme {
    let c = widget.color();
    draw::Theme { text: (f64::from(c.red()), f64::from(c.green()), f64::from(c.blue())) }
}

