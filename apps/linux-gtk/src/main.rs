//! Samband instrument panel: one window, everything visible, in the
//! system's GTK theme.

mod settings;

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use samband_core::{
    CallConfig, CallIn, Command, EndReason, Event, Identity, PROFILES, Profile, Rate, Role, Route,
};
use samband_gtk::draw;
use samband_panel::{Link, METER_FLOOR_DB, Panel, Series, Severity, fingerprint};
use samband_proto::{DIRECT_PORT, base32};
use samband_proto::handshake::NO_PSK;
use settings::Settings;
use tokio::sync::mpsc as tokio_mpsc;

const STATS_INTERVAL: Duration = Duration::from_millis(200);
const UI_TICK: Duration = Duration::from_millis(50);
/// How long the result of a finished call stays on the panel before the
/// station goes back to standing by.
const ENDED_HOLD: Duration = Duration::from_secs(3);

/// All the styling of our own; everything else is the system theme. State
/// colours use the theme's own semantic colours, and the top of the level
/// meters warns instead of signalling "full".
const CSS: &str = "
label.success, image.success { color: @success_color; }
label.warning, image.warning { color: @warning_color; }
label.error, image.error { color: @error_color; }
levelbar.audio block.full { background-color: @warning_color; }
";

const SUITE: &str = "Noise IKpsk2 · X25519 · ChaCha20-Poly1305 · BLAKE2s";

/// What the engine thread reports to the window.
enum Message {
    Event(Event),
    AudioError(String),
    Ended(Result<EndReason, String>),
}

struct Engine {
    commands: tokio_mpsc::UnboundedSender<Command>,
    messages: mpsc::Receiver<Message>,
}

/// Run one listen or call on its own thread, with audio devices that open
/// only when the call is up.
fn spawn_engine(cfg: CallConfig) -> Engine {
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

/// What to do once the running engine has stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Show the outcome, then stand by again.
    Standby,
    /// Place the call the operator asked for.
    Call,
    /// Settings changed: stand by again at once.
    Restart,
}

struct App {
    identity: Option<Identity>,
    settings: Settings,
    panel: Panel,
    engine: Option<Engine>,
    next: Next,
    standby_at: Option<Instant>,
    started: Instant,
    /// Checks callers' codes; kept across calls so a code works only once.
    call_in: Option<Arc<CallIn>>,
    /// The code typed for the call being placed.
    call_in_code: Option<u32>,
    /// Why this station must not make calls (failed self-test or key).
    blocked: Option<String>,
}

impl App {
    fn profile(&self) -> &'static Profile {
        Profile::by_name(&self.settings.profile).unwrap_or(&PROFILES[3])
    }

    fn rate(&self) -> Rate {
        if self.settings.auto_rate { Rate::Auto { cap: self.profile() } } else { Rate::Fixed(self.profile()) }
    }

    /// Rebuild the call-in checker after the secret changed.
    fn renew_call_in(&mut self) {
        self.call_in = self.settings.call_in().ok().flatten().map(CallIn::new);
    }

    fn config(&self, role: Role) -> Result<CallConfig, String> {
        if let Some(reason) = &self.blocked {
            return Err(reason.clone());
        }
        let identity = self.identity.clone().ok_or("no identity key")?;
        let peer = self.settings.peer()?;
        let psk = self.settings.pairing_secret()?;
        let (relay, direct) = (self.settings.relay()?, self.settings.direct()?);
        let route = match (role, direct, relay) {
            (Role::Caller, Some(remote), _) => Route::Direct { remote: Some(remote) },
            (_, _, Some((addr, key))) => Route::Relay { addr, key },
            (Role::Caller, None, None) => return Err("no direct address or relay set for this contact".into()),
            (Role::Listener, _, None) => Route::Direct { remote: None },
        };
        // Only a direct listener needs the well-known port.
        let port = match (role, route) {
            (Role::Listener, Route::Direct { .. }) => std::env::var("SAMBAND_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(DIRECT_PORT),
            _ => 0,
        };
        Ok(CallConfig {
            identity,
            peer,
            psk: psk.unwrap_or(NO_PSK),
            role,
            route,
            bind: SocketAddr::from(([0, 0, 0, 0], port)),
            rate: self.rate(),
            tfs: self.settings.tfs,
            totp_code: self.call_in_code.filter(|_| role == Role::Caller),
            call_in: self.call_in.clone().filter(|_| role == Role::Listener),
            playout_delay_ms: 120,
            drop_percent: 0,
            auto_accept: false,
            duplex: self.settings.duplex,
            stats_interval: STATS_INTERVAL,
        })
    }

    fn start(&mut self, role: Role) {
        self.standby_at = None;
        self.next = Next::Standby;
        match self.config(role) {
            Ok(cfg) => {
                self.panel.begin(role, cfg.route, cfg.peer, cfg.psk != NO_PSK);
                self.engine = Some(spawn_engine(cfg));
            }
            Err(e) if self.blocked.is_none() && self.settings.peer_key.trim().is_empty() => {
                // Nothing configured yet is not a fault.
                let _ = e;
                self.panel = Panel::new(STATS_INTERVAL);
            }
            Err(e) => self.panel.failed(e),
        }
    }

    fn send(&self, command: Command) {
        if let Some(engine) = &self.engine {
            let _ = engine.commands.send(command);
        }
    }

    /// Stop whatever runs and then do `next`.
    fn stop_then(&mut self, next: Next) {
        if self.engine.is_some() {
            self.next = next;
            self.send(Command::Hangup);
        } else {
            match next {
                Next::Call => self.start(Role::Caller),
                Next::Standby | Next::Restart => self.start(Role::Listener),
            }
        }
    }

    /// Take in what the engine reported since the last tick.
    fn pump(&mut self) -> Option<(bool, bool)> {
        let mut mode_change = None;
        let mut ended = None;
        if let Some(engine) = &self.engine {
            while let Ok(message) = engine.messages.try_recv() {
                match message {
                    Message::Event(event) => {
                        if let Event::Mode { duplex, tfs } = event {
                            mode_change = Some((duplex, tfs));
                        }
                        self.panel.apply(&event);
                    }
                    Message::AudioError(e) => self.panel.remark(format!("audio: {e}")),
                    Message::Ended(result) => ended = Some(result),
                }
            }
        }
        if let Some(result) = ended {
            self.engine = None;
            match (std::mem::replace(&mut self.next, Next::Standby), result) {
                (Next::Call, _) => self.start(Role::Caller),
                (Next::Restart, _) => self.start(Role::Listener),
                (Next::Standby, Ok(reason)) => {
                    self.panel.ended(reason);
                    self.standby_at = Some(Instant::now() + ENDED_HOLD);
                }
                (Next::Standby, Err(e)) => self.panel.failed(e),
            }
        }
        if self.engine.is_none() && self.standby_at.is_some_and(|at| Instant::now() >= at) {
            self.start(Role::Listener);
        }
        mode_change
    }
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn framed(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    child.set_margin_top(8);
    child.set_margin_bottom(10);
    child.set_margin_start(12);
    child.set_margin_end(12);
    let frame = gtk::Frame::new(Some(title));
    frame.set_child(Some(child));
    frame
}

/// Give a widget one of the theme's semantic colours, or none.
fn set_tone(widget: &impl IsA<gtk::Widget>, tone: Option<&str>) {
    for class in ["success", "warning", "error"] {
        if Some(class) == tone {
            widget.add_css_class(class);
        } else {
            widget.remove_css_class(class);
        }
    }
}

/// A caption above a large value, as used for the link figures.
fn tile(grid: &gtk::Grid, column: i32, row: i32, caption: &str) -> gtk::Label {
    let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cell.set_hexpand(true);
    cell.append(&label(caption, &["caption", "dim-label"]));
    let value = label("–", &["title-3", "numeric"]);
    cell.append(&value);
    grid.attach(&cell, column, row, 1, 1);
    value
}

/// Widgets the regular refresh writes to.
struct Ui {
    state: gtk::Label,
    peer: gtk::Label,
    route: gtk::Label,
    cipher: gtk::Label,
    clock: gtk::Label,
    mode: gtk::Label,
    sending: gtk::Label,
    receiving: gtk::Label,
    mic_bar: gtk::LevelBar,
    mic_value: gtk::Label,
    speaker_bar: gtk::LevelBar,
    speaker_value: gtk::Label,
    tiles: [gtk::Label; 8],
    counters: [gtk::Label; 6],
    log: gtk::Label,
    verdict_icon: gtk::Image,
    verdict: gtk::Label,
    strip: gtk::DrawingArea,
    graphs: gtk::DrawingArea,
    call: gtk::Button,
    answer: gtk::Button,
    hangup: gtk::Button,
    talk: gtk::Button,
}

impl Ui {
    fn refresh(&self, app: &App) {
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
        self.peer.set_text(&match &panel.peer {
            None => "not set".to_string(),
            Some(key) => {
                let trust = if panel.paired { "paired with secret" } else { "key only, no pairing secret" };
                let proof = if authenticated { "authenticated" } else { "not yet authenticated" };
                format!("{}   ({trust}; {proof})", fingerprint(key))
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

        let configured = !app.settings.peer_key.trim().is_empty();
        self.call.set_sensitive(
            configured && matches!(link, Link::Idle | Link::Standby | Link::Registering | Link::Ended(_) | Link::Failed(_)),
        );
        self.answer.set_sensitive(*link == Link::Ringing);
        self.hangup.set_sensitive(matches!(link, Link::Calling { .. } | Link::Secure | Link::Ringing | Link::InCall));
        self.talk.set_sensitive(in_call && !app.settings.duplex);
        self.strip.queue_draw();
        self.graphs.queue_draw();
    }
}

fn theme_of(widget: &gtk::DrawingArea) -> draw::Theme {
    let c = widget.color();
    draw::Theme { text: (f64::from(c.red()), f64::from(c.green()), f64::from(c.blue())) }
}

fn build_ui(application: &gtk::Application) {
    let provider = gtk::CssProvider::new();
    #[allow(deprecated)] // load_from_string needs GTK 4.12; this works everywhere.
    provider.load_from_data(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let settings = Settings::load();
    let mut panel = Panel::new(STATS_INTERVAL);
    let identity = match settings::identity() {
        Ok(identity) => Some(identity),
        Err(e) => {
            panel.failed(format!("identity key: {e}"));
            None
        }
    };
    let own_key = identity.as_ref().map_or("unavailable".to_string(), |i| hex::encode(i.public()));
    // Built-in test: no calls unless every primitive and codec checks out.
    let selftest = samband_core::selftest();
    let failed: Vec<&str> = selftest.iter().filter(|l| !l.passed).map(|l| l.name.as_str()).collect();
    let blocked = (!failed.is_empty()).then(|| format!("self-test failed: {}", failed.join(", ")));
    let selftest_note = match &blocked {
        None => "self-test OK",
        Some(_) => "SELF-TEST FAILED",
    };
    let app = Rc::new(RefCell::new(App {
        identity,
        settings: settings.clone(),
        panel,
        engine: None,
        next: Next::Standby,
        standby_at: None,
        started: Instant::now(),
        call_in: None,
        call_in_code: None,
        blocked,
    }));
    app.borrow_mut().renew_call_in();

    // ---- Status ------------------------------------------------------------
    let state = label("", &["title-1"]);
    state.set_width_chars(13);
    state.set_valign(gtk::Align::Center);
    let facts = gtk::Grid::new();
    facts.set_column_spacing(12);
    facts.set_row_spacing(4);
    facts.set_hexpand(true);
    facts.set_valign(gtk::Align::Center);
    let peer = label("", &["monospace"]);
    let route = label("", &[]);
    let cipher = label(&format!("{SUITE}   ({selftest_note})"), &[]);
    cipher.set_tooltip_text(Some(&format!(
        "Start-up self-test: {} of {} checks passed (cryptographic known answers and a round trip through every codec profile)",
        selftest.iter().filter(|l| l.passed).count(),
        selftest.len()
    )));
    for (row, (name, value)) in [("Contact", &peer), ("Route", &route), ("Cipher", &cipher)].into_iter().enumerate() {
        value.set_ellipsize(gtk::pango::EllipsizeMode::End);
        value.set_selectable(true);
        facts.attach(&label(name, &["dim-label"]), 0, row as i32, 1, 1);
        facts.attach(value, 1, row as i32, 1, 1);
    }
    let clock = label("–", &["title-2", "numeric"]);
    clock.set_xalign(1.0);
    let mode = label("", &["dim-label"]);
    mode.set_xalign(1.0);
    let sending = label("Sending", &["caption-heading"]);
    let receiving = label("Receiving", &["caption-heading"]);
    let activity = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    activity.set_halign(gtk::Align::End);
    activity.append(&sending);
    activity.append(&receiving);
    let timing = gtk::Box::new(gtk::Orientation::Vertical, 2);
    timing.set_valign(gtk::Align::Center);
    timing.append(&clock);
    timing.append(&mode);
    timing.append(&activity);
    let status = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    status.append(&state);
    status.append(&facts);
    status.append(&timing);

    // ---- Audio levels ------------------------------------------------------
    let meter = || {
        let bar = gtk::LevelBar::for_interval(0.0, f64::from(-METER_FLOOR_DB));
        bar.add_css_class("audio");
        bar.set_hexpand(true);
        bar.set_valign(gtk::Align::Center);
        // One change of colour only: above -12 dBFS the signal is hot.
        bar.remove_offset_value(Some("low"));
        bar.add_offset_value("high", f64::from(-METER_FLOOR_DB) - 12.0);
        bar.add_offset_value("full", f64::from(-METER_FLOOR_DB));
        let value = label("–", &["numeric"]);
        value.set_width_chars(9);
        value.set_xalign(1.0);
        (bar, value)
    };
    let (mic_bar, mic_value) = meter();
    let (speaker_bar, speaker_value) = meter();
    let audio = gtk::Grid::new();
    audio.set_column_spacing(12);
    audio.set_row_spacing(10);
    audio.set_valign(gtk::Align::Center);
    for (row, (name, bar, value)) in
        [("Microphone", &mic_bar, &mic_value), ("Speaker", &speaker_bar, &speaker_value)].into_iter().enumerate()
    {
        audio.attach(&label(name, &[]), 0, row as i32, 1, 1);
        audio.attach(bar, 1, row as i32, 1, 1);
        audio.attach(value, 2, row as i32, 1, 1);
    }
    let audio_frame = framed("Audio", &audio);
    audio_frame.set_hexpand(true);

    // ---- Link figures ------------------------------------------------------
    let figures = gtk::Grid::new();
    figures.set_column_spacing(18);
    figures.set_row_spacing(8);
    let captions =
        ["Sent", "Received", "Loss here", "Loss at peer", "Profile", "Round trip", "Jitter", "Playout buffer"];
    let tiles: [gtk::Label; 8] =
        std::array::from_fn(|i| tile(&figures, (i % 4) as i32, (i / 4) as i32, captions[i]));
    let figures_frame = framed("Link", &figures);
    figures_frame.set_hexpand(true);
    let instruments = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    instruments.append(&audio_frame);
    instruments.append(&figures_frame);

    // ---- Drawn instruments -------------------------------------------------
    let strip = gtk::DrawingArea::new();
    strip.set_content_height(44);
    {
        let app = app.clone();
        strip.set_draw_func(move |area, cr, width, height| {
            draw::strip(cr, f64::from(width), f64::from(height), &app.borrow().panel, theme_of(area));
        });
    }
    let graphs = gtk::DrawingArea::new();
    graphs.set_content_height(170);
    graphs.set_vexpand(true);
    {
        let app = app.clone();
        graphs.set_draw_func(move |area, cr, width, height| {
            draw::graphs(cr, f64::from(width), f64::from(height), &app.borrow().panel, theme_of(area));
        });
    }
    let graphs_frame = framed("History", &graphs);
    graphs_frame.set_vexpand(true);

    // ---- Counters, log, verdict --------------------------------------------
    let counter_grid = gtk::Grid::new();
    counter_grid.set_column_spacing(18);
    counter_grid.set_row_spacing(6);
    let counter_names =
        ["Failed authentication", "Replays", "Concealed (20 ms)", "Late", "Resynchronised", "Ran dry"];
    let counters: [gtk::Label; 6] = std::array::from_fn(|i| {
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
        cell.append(&label(counter_names[i], &["caption", "dim-label"]));
        let value = label("0", &["heading", "numeric"]);
        cell.append(&value);
        counter_grid.attach(&cell, (i % 3) as i32, (i / 3) as i32, 1, 1);
        value
    });
    let log = label("", &["caption", "numeric"]);
    log.set_yalign(0.0);
    log.set_ellipsize(gtk::pango::EllipsizeMode::End);
    log.set_lines(4);
    log.set_hexpand(true);
    log.set_selectable(true);
    let log_frame = framed("Connection log", &log);
    log_frame.set_hexpand(true);
    let details = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    details.append(&framed("Integrity and playout", &counter_grid));
    details.append(&log_frame);

    let verdict_icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
    let verdict = label("", &["heading"]);
    verdict.set_wrap(true);
    verdict.set_hexpand(true);
    let verdict_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    verdict_row.append(&verdict_icon);
    verdict_row.append(&verdict);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.append(&status);
    content.append(&instruments);
    content.append(&framed("Incoming packets", &strip));
    content.append(&graphs_frame);
    content.append(&details);
    content.append(&verdict_row);

    // ---- Controls ----------------------------------------------------------
    let call = gtk::Button::with_label("Call");
    call.add_css_class("suggested-action");
    let answer = gtk::Button::with_label("Answer");
    answer.add_css_class("suggested-action");
    let hangup = gtk::Button::with_label("Hang Up");
    hangup.add_css_class("destructive-action");
    let talk = gtk::Button::with_label("Hold to Talk (Space)");
    let duplex = gtk::ToggleButton::with_label("Duplex");
    duplex.set_tooltip_text(Some("On: both sides talk freely. Off: push-to-talk."));
    duplex.set_active(settings.duplex);
    let profile_names: Vec<String> = PROFILES
        .iter()
        .map(|p| format!("{}  {:.2} kbit/s", p.name.to_uppercase(), p.wire_bitrate() as f32 / 1000.0))
        .collect();
    let profile = gtk::DropDown::from_strings(&profile_names.iter().map(String::as_str).collect::<Vec<_>>());
    profile.set_tooltip_text(Some("Bitrate profile for what this station sends"));
    profile.set_selected(PROFILES.iter().position(|p| p.name == settings.profile).unwrap_or(3) as u32);
    let auto_rate = gtk::ToggleButton::with_label("Auto");
    auto_rate.set_tooltip_text(Some(
        "Choose the profile from the peer's loss reports, never above the selected one",
    ));
    auto_rate.set_active(settings.auto_rate);
    let tfs = gtk::ToggleButton::with_label("Constant Rate");
    tfs.set_tooltip_text(Some(
        "Send fixed-size packets at a fixed interval, also in silence, so an observer cannot see who talks when. Costs bandwidth.",
    ));
    tfs.set_active(settings.tfs);
    let code = gtk::Entry::new();
    code.set_placeholder_text(Some("Call-in code"));
    code.set_max_width_chars(12);
    code.set_width_chars(12);
    code.set_input_purpose(gtk::InputPurpose::Digits);
    code.set_tooltip_text(Some("The current code from your authenticator, if the contact requires one"));
    let controls = gtk::ActionBar::new();
    controls.pack_start(&code);
    controls.pack_start(&call);
    controls.pack_start(&answer);
    controls.pack_start(&hangup);
    controls.pack_start(&talk);
    controls.pack_end(&profile);
    controls.pack_end(&auto_rate);
    controls.pack_end(&tfs);
    controls.pack_end(&duplex);

    // ---- Setup form --------------------------------------------------------
    let form = gtk::Grid::new();
    form.set_row_spacing(6);
    form.set_column_spacing(12);
    form.set_margin_top(12);
    form.set_margin_bottom(12);
    form.set_margin_start(12);
    form.set_margin_end(12);
    let own = label(&own_key, &["monospace"]);
    own.set_selectable(true);
    let entry = |text: &str, hint: &str| {
        let e = gtk::Entry::new();
        e.set_text(text);
        e.set_placeholder_text(Some(hint));
        e.set_hexpand(true);
        e
    };
    let peer_key = entry(&settings.peer_key, "The contact's public key, 64 hex digits");
    let psk = entry(&settings.psk, "Optional; the same 64 hex digits on both stations");
    let generate = gtk::Button::with_label("Generate");
    let direct = entry(&settings.direct_address, "Optional; host or host:port (default port 7927) to call directly");
    let relay_address = entry(&settings.relay_address, "Optional; host or host:port (default port 7919)");
    let relay_key = entry(&settings.relay_key, "The relay's public key, 64 hex digits");
    let call_in_secret = entry(
        &settings.call_in_secret,
        "Optional; when set, callers must give the current code for this secret (base32)",
    );
    let generate_call_in = gtk::Button::with_label("Generate");
    generate_call_in.set_tooltip_text(Some(
        "Create a secret. Enter it in the caller's authenticator app or token as a time-based (TOTP) key.",
    ));
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    let error = label("", &["error"]);
    let rows: [(&str, &gtk::Widget, Option<&gtk::Widget>); 7] = [
        ("This station's key", own.upcast_ref(), None),
        ("Contact key", peer_key.upcast_ref(), None),
        ("Pairing secret", psk.upcast_ref(), Some(generate.upcast_ref())),
        ("Direct address", direct.upcast_ref(), None),
        ("Relay address", relay_address.upcast_ref(), None),
        ("Relay key", relay_key.upcast_ref(), None),
        ("Call-in secret", call_in_secret.upcast_ref(), Some(generate_call_in.upcast_ref())),
    ];
    for (row, (name, widget, extra)) in rows.into_iter().enumerate() {
        form.attach(&label(name, &["dim-label"]), 0, row as i32, 1, 1);
        form.attach(widget, 1, row as i32, if extra.is_some() { 1 } else { 2 }, 1);
        if let Some(extra) = extra {
            form.attach(extra, 2, row as i32, 1, 1);
        }
    }
    form.attach(&error, 1, 7, 1, 1);
    form.attach(&apply, 2, 7, 1, 1);
    let revealer = gtk::Revealer::new();
    revealer.set_child(Some(&form));
    revealer.set_reveal_child(settings.peer_key.trim().is_empty());

    let setup_toggle = gtk::ToggleButton::with_label("Setup");
    setup_toggle.set_active(revealer.reveals_child());
    let header = gtk::HeaderBar::new();
    header.pack_end(&setup_toggle);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&revealer);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    root.append(&content);
    root.append(&controls);

    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("Samband")
        .default_width(1000)
        .default_height(760)
        .child(&root)
        .build();
    window.set_titlebar(Some(&header));

    let ui = Ui {
        state,
        peer,
        route,
        cipher,
        clock,
        mode,
        sending,
        receiving,
        mic_bar,
        mic_value,
        speaker_bar,
        speaker_value,
        tiles,
        counters,
        log,
        verdict_icon,
        verdict,
        strip,
        graphs,
        call: call.clone(),
        answer: answer.clone(),
        hangup: hangup.clone(),
        talk: talk.clone(),
    };

    // ---- Behaviour ---------------------------------------------------------
    {
        let (app, code) = (app.clone(), code.clone());
        call.connect_clicked(move |_| {
            let mut app = app.borrow_mut();
            app.call_in_code = code.text().trim().parse().ok();
            // A code is good for one call; do not offer it again.
            code.set_text("");
            app.stop_then(Next::Call);
        });
    }
    {
        let app = app.clone();
        answer.connect_clicked(move |_| app.borrow().send(Command::Accept));
    }
    {
        let app = app.clone();
        hangup.connect_clicked(move |_| {
            let mut app = app.borrow_mut();
            app.next = Next::Standby;
            app.send(Command::Hangup);
        });
    }
    {
        // Push-to-talk by mouse: the button would swallow press and release,
        // so listen in the capture phase.
        let gesture = gtk::GestureClick::new();
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        let down = app.clone();
        gesture.connect_pressed(move |_, _, _, _| down.borrow().send(Command::Talk(true)));
        let up = app.clone();
        gesture.connect_released(move |_, _, _, _| up.borrow().send(Command::Talk(false)));
        let cancel = app.clone();
        gesture.connect_cancel(move |_, _| cancel.borrow().send(Command::Talk(false)));
        talk.add_controller(gesture);
    }
    {
        // Push-to-talk by keyboard: hold the space bar.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (down, talk_down, setup_down) = (app.clone(), talk.clone(), revealer.clone());
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::space || setup_down.reveals_child() || !talk_down.is_sensitive() {
                return glib::Propagation::Proceed;
            }
            talk_down.set_state_flags(gtk::StateFlags::ACTIVE, false);
            down.borrow().send(Command::Talk(true));
            glib::Propagation::Stop
        });
        let (up, talk_up) = (app.clone(), talk.clone());
        keys.connect_key_released(move |_, key, _, _| {
            if key == gdk::Key::space {
                talk_up.unset_state_flags(gtk::StateFlags::ACTIVE);
                up.borrow().send(Command::Talk(false));
            }
        });
        window.add_controller(keys);
    }
    {
        let app = app.clone();
        duplex.connect_toggled(move |toggle| {
            let mut app = app.borrow_mut();
            app.settings.duplex = toggle.is_active();
            let _ = app.settings.save();
            app.send(Command::Duplex(toggle.is_active()));
        });
    }
    {
        let app = app.clone();
        profile.connect_selected_notify(move |dropdown| {
            let Some(chosen) = PROFILES.get(dropdown.selected() as usize) else { return };
            let mut app = app.borrow_mut();
            app.settings.profile = chosen.name.to_string();
            let _ = app.settings.save();
            app.send(Command::Rate(app.rate()));
        });
    }
    {
        let app = app.clone();
        auto_rate.connect_toggled(move |toggle| {
            let mut app = app.borrow_mut();
            app.settings.auto_rate = toggle.is_active();
            let _ = app.settings.save();
            app.send(Command::Rate(app.rate()));
        });
    }
    {
        let app = app.clone();
        tfs.connect_toggled(move |toggle| {
            let mut app = app.borrow_mut();
            app.settings.tfs = toggle.is_active();
            let _ = app.settings.save();
            app.send(Command::Tfs(toggle.is_active()));
        });
    }
    {
        let call_in_secret = call_in_secret.clone();
        generate_call_in.connect_clicked(move |_| {
            // 20 random bytes, the size authenticators expect.
            if let Ok(random) = Identity::generate() {
                call_in_secret.set_text(&base32::encode(&random.secret()[..20]));
            }
        });
    }
    {
        let revealer = revealer.clone();
        setup_toggle.connect_toggled(move |toggle| revealer.set_reveal_child(toggle.is_active()));
    }
    {
        let psk = psk.clone();
        generate.connect_clicked(move |_| {
            // A fresh X25519 private key is 32 uniformly random bytes.
            if let Ok(random) = Identity::generate() {
                psk.set_text(&hex::encode(random.secret()));
            }
        });
    }
    {
        let (app, error, setup_toggle) = (app.clone(), error.clone(), setup_toggle.clone());
        apply.connect_clicked(move |_| {
            let mut app = app.borrow_mut();
            let candidate = Settings {
                peer_key: peer_key.text().trim().to_string(),
                psk: psk.text().trim().to_string(),
                direct_address: direct.text().trim().to_string(),
                relay_address: relay_address.text().trim().to_string(),
                relay_key: relay_key.text().trim().to_string(),
                call_in_secret: call_in_secret.text().trim().to_string(),
                ..app.settings.clone()
            };
            let checked = candidate
                .peer()
                .and_then(|_| candidate.pairing_secret())
                .and_then(|_| candidate.relay())
                .and_then(|_| candidate.direct())
                .and_then(|_| candidate.call_in())
                .and_then(|_| candidate.save());
            match checked {
                Err(e) => error.set_text(&e),
                Ok(()) if app.panel.link.is_secure() => {
                    error.set_text("Saved; takes effect after the current call.");
                    let new_secret = candidate.call_in_secret != app.settings.call_in_secret;
                    app.settings = candidate;
                    if new_secret {
                        app.renew_call_in();
                    }
                }
                Ok(()) => {
                    error.set_text("");
                    // Keep the used-code memory unless the secret changed.
                    let new_secret = candidate.call_in_secret != app.settings.call_in_secret;
                    app.settings = candidate;
                    if new_secret {
                        app.renew_call_in();
                    }
                    app.stop_then(Next::Restart);
                    setup_toggle.set_active(false);
                }
            }
        });
    }
    {
        // Regular tick: take in engine reports and show them.
        let app = app.clone();
        glib::timeout_add_local(UI_TICK, move || {
            let mode_change = app.borrow_mut().pump();
            if let Some((peer_duplex, peer_tfs)) = mode_change {
                // Updates the settings through the toggles' own handlers.
                duplex.set_active(peer_duplex);
                tfs.set_active(peer_tfs);
            }
            ui.refresh(&app.borrow());
            glib::ControlFlow::Continue
        });
    }

    // `samband-gtk --call` places the call at once instead of standing by.
    let role = if std::env::args().any(|a| a == "--call") { Role::Caller } else { Role::Listener };
    app.borrow_mut().start(role);
    window.present();
}

fn main() -> glib::ExitCode {
    let application = gtk::Application::builder()
        .application_id("se.samband.Panel")
        // Two stations on one desktop must not collapse into one window.
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.connect_activate(build_ui);
    // Our own options are read in build_ui; GTK gets none to parse.
    application.run_with_args::<&str>(&[])
}
