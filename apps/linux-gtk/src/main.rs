//! Samband instrument panel: one window, everything visible.

mod settings;

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use samband_core::{CallConfig, Command, EndReason, Event, Identity, PROFILES, Profile, Role, Route};
use samband_gtk::draw;
use samband_panel::{Link, Panel};
use samband_proto::DIRECT_PORT;
use samband_proto::handshake::NO_PSK;
use settings::Settings;
use tokio::sync::mpsc as tokio_mpsc;

const STATS_INTERVAL: Duration = Duration::from_millis(200);
const UI_TICK: Duration = Duration::from_millis(50);
/// How long the result of a finished call stays on the panel before the
/// station goes back to standing by.
const ENDED_HOLD: Duration = Duration::from_secs(3);

const CSS: &str = "
window { background-color: #121518; }
.controls { background-color: #1b1f24; border-top: 1px solid #333a42; padding: 10px 12px; }
.setup { background-color: #1b1f24; border-top: 1px solid #333a42; padding: 12px; }
.controls button, .setup button {
  font-family: monospace; font-weight: bold; border-radius: 2px; min-height: 34px;
  padding: 0 16px; background-image: none; background-color: #2a3036; color: #d1dae3;
  border: 1px solid #3d4650;
}
.controls button:disabled, .setup button:disabled { color: #5a646e; background-color: #20252a; }
.controls button.call:not(:disabled) { background-color: #1f6f43; color: #ffffff; }
.controls button.hangup:not(:disabled) { background-color: #8a2b2b; color: #ffffff; }
.controls button.talk:not(:disabled) { background-color: #7a5600; color: #ffffff; min-width: 190px; }
.controls button.talk:active, .controls button.talk.keyed { background-color: #ffb000; color: #101214; }
.controls button:checked { background-color: #3a4a5a; }
.setup label { font-family: monospace; color: #78868f; font-size: 11px; }
.setup label.value { color: #d1dae3; font-size: 13px; }
.setup label.error { color: #ff4d4d; font-size: 12px; }
.setup entry { font-family: monospace; font-size: 12px; min-height: 30px; }
";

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
}

impl App {
    fn profile(&self) -> &'static Profile {
        Profile::by_name(&self.settings.profile).unwrap_or(&PROFILES[3])
    }

    fn config(&self, role: Role) -> Result<CallConfig, String> {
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
            profile: self.profile(),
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
            Err(e) if self.settings.peer_key.trim().is_empty() => {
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
    fn pump(&mut self) -> Option<bool> {
        let mut mode_change = None;
        let mut ended = None;
        if let Some(engine) = &self.engine {
            while let Ok(message) = engine.messages.try_recv() {
                match message {
                    Message::Event(event) => {
                        if let Event::Mode { duplex } = event {
                            mode_change = Some(duplex);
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

fn button(label: &str, class: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class(class);
    b
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label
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
    let app = Rc::new(RefCell::new(App {
        identity,
        settings: settings.clone(),
        panel,
        engine: None,
        next: Next::Standby,
        standby_at: None,
        started: Instant::now(),
    }));

    // ---- Instruments -------------------------------------------------------
    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_content_width(1000);
    area.set_content_height(640);
    {
        let app = app.clone();
        area.set_draw_func(move |_, cr, width, height| {
            let app = app.borrow();
            let blink = (app.started.elapsed().as_millis() / 500).is_multiple_of(2);
            draw::draw(cr, f64::from(width), f64::from(height), &app.panel, blink);
        });
    }

    // ---- Controls ----------------------------------------------------------
    let call = button("CALL", "call");
    let answer = button("ANSWER", "call");
    let hangup = button("HANG UP", "hangup");
    let talk = button("HOLD TO TALK  [SPACE]", "talk");
    let duplex = gtk::ToggleButton::with_label("DUPLEX");
    duplex.set_active(settings.duplex);
    let profile_names: Vec<String> = PROFILES
        .iter()
        .map(|p| format!("{}  {:.2} kbit/s", p.name.to_uppercase(), p.wire_bitrate() as f32 / 1000.0))
        .collect();
    let profile = gtk::DropDown::from_strings(&profile_names.iter().map(String::as_str).collect::<Vec<_>>());
    profile.set_selected(PROFILES.iter().position(|p| p.name == settings.profile).unwrap_or(3) as u32);
    let setup_toggle = gtk::ToggleButton::with_label("SETUP");

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.add_css_class("controls");
    for widget in [call.upcast_ref::<gtk::Widget>(), answer.upcast_ref(), hangup.upcast_ref(), talk.upcast_ref()] {
        controls.append(widget);
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    controls.append(&spacer);
    controls.append(&duplex);
    controls.append(&profile);
    controls.append(&setup_toggle);

    // ---- Setup form --------------------------------------------------------
    let grid = gtk::Grid::new();
    grid.add_css_class("setup");
    grid.set_row_spacing(6);
    grid.set_column_spacing(12);
    let own = gtk::Label::new(Some(&own_key));
    own.set_selectable(true);
    own.set_xalign(0.0);
    own.add_css_class("value");
    let entry = |text: &str, hint: &str| {
        let e = gtk::Entry::new();
        e.set_text(text);
        e.set_placeholder_text(Some(hint));
        e.set_hexpand(true);
        e
    };
    let peer_key = entry(&settings.peer_key, "the contact's public key, 64 hex digits");
    let psk = entry(&settings.psk, "optional; the same 64 hex digits on both stations");
    let generate = button("GENERATE", "plain");
    let direct = entry(&settings.direct_address, "optional; host or host:port (default port 7927) to call directly");
    let relay_address = entry(&settings.relay_address, "optional; host or host:port (default port 7919)");
    let relay_key = entry(&settings.relay_key, "the relay's public key, 64 hex digits");
    let apply = button("APPLY", "plain");
    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.add_css_class("error");
    let rows: [(&str, &gtk::Widget, Option<&gtk::Widget>); 6] = [
        ("THIS STATION'S KEY (give this to the contact)", own.upcast_ref(), None),
        ("CONTACT KEY", peer_key.upcast_ref(), None),
        ("PAIRING SECRET", psk.upcast_ref(), Some(generate.upcast_ref())),
        ("DIRECT ADDRESS", direct.upcast_ref(), None),
        ("RELAY ADDRESS", relay_address.upcast_ref(), None),
        ("RELAY KEY", relay_key.upcast_ref(), None),
    ];
    for (row, (name, widget, extra)) in rows.into_iter().enumerate() {
        grid.attach(&caption(name), 0, row as i32, 1, 1);
        grid.attach(widget, 1, row as i32, if extra.is_some() { 1 } else { 2 }, 1);
        if let Some(extra) = extra {
            grid.attach(extra, 2, row as i32, 1, 1);
        }
    }
    grid.attach(&error, 1, 6, 1, 1);
    grid.attach(&apply, 2, 6, 1, 1);
    let revealer = gtk::Revealer::new();
    revealer.set_child(Some(&grid));
    revealer.set_reveal_child(settings.peer_key.trim().is_empty());
    setup_toggle.set_active(revealer.reveals_child());

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&area);
    root.append(&controls);
    root.append(&revealer);

    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("Samband")
        .child(&root)
        .build();

    // ---- Behaviour ---------------------------------------------------------
    {
        let app = app.clone();
        call.connect_clicked(move |_| app.borrow_mut().stop_then(Next::Call));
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
            talk_down.add_css_class("keyed");
            down.borrow().send(Command::Talk(true));
            glib::Propagation::Stop
        });
        let (up, talk_up) = (app.clone(), talk.clone());
        keys.connect_key_released(move |_, key, _, _| {
            if key == gdk::Key::space {
                talk_up.remove_css_class("keyed");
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
            app.send(Command::Profile(chosen));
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
                ..app.settings.clone()
            };
            let checked = candidate
                .peer()
                .and_then(|_| candidate.pairing_secret())
                .and_then(|_| candidate.relay())
                .and_then(|_| candidate.direct())
                .and_then(|_| candidate.save());
            match checked {
                Err(e) => error.set_text(&e),
                Ok(()) if app.panel.link.is_secure() => {
                    error.set_text("saved; takes effect after the current call");
                    app.settings = candidate;
                }
                Ok(()) => {
                    error.set_text("");
                    app.settings = candidate;
                    app.stop_then(Next::Restart);
                    setup_toggle.set_active(false);
                }
            }
        });
    }
    {
        // Regular tick: take in engine reports, enable what makes sense now,
        // redraw.
        let app = app.clone();
        glib::timeout_add_local(UI_TICK, move || {
            let mode_change = app.borrow_mut().pump();
            if let Some(peer_duplex) = mode_change {
                // Updates the setting through the toggle's own handler.
                duplex.set_active(peer_duplex);
            }
            let app = app.borrow();
            let link = &app.panel.link;
            let configured = !app.settings.peer_key.trim().is_empty();
            call.set_sensitive(
                configured
                    && matches!(link, Link::Idle | Link::Standby | Link::Registering | Link::Ended(_) | Link::Failed(_)),
            );
            answer.set_sensitive(*link == Link::Ringing);
            hangup.set_sensitive(matches!(link, Link::Calling { .. } | Link::Secure | Link::Ringing | Link::InCall));
            talk.set_sensitive(*link == Link::InCall && !app.settings.duplex);
            area.queue_draw();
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
