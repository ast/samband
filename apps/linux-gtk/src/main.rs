//! Samband instrument panel: one window, everything visible, in the
//! system's GTK theme.

mod app;
mod engine;
mod pairing;
mod view;
mod widgets;

use std::cell::RefCell;
use std::rc::Rc;

use app::{App, Next, parse_key};
use engine::UI_TICK;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use samband_core::{Command, Identity, PROFILES, Role};
use samband_gtk::draw;
use samband_panel::METER_FLOOR_DB;
use samband_proto::base32;
use samband_store::{Relay, Store};
use view::{Ui, theme_of};
use widgets::{framed, label, tile};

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

/// Rebuild the contact list from the store, keeping the selection.
fn fill_contacts(list: &gtk::ListBox, app: &App) {
    while let Some(row) = list.first_child() {
        list.remove(&row);
    }
    let (now, expiry_days) = (samband_store::now(), app.station().expiry_days);
    for contact in app.contacts() {
        let name = label(&contact.name, &["heading"]);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let (status, tone) = if contact.expired(expiry_days, now) {
            ("Expired: pair again".to_string(), Some("error"))
        } else if contact.secret().is_none() {
            ("Key only, no pairing secret".to_string(), Some("warning"))
        } else {
            let left = contact.days_left(expiry_days, now).map_or(String::new(), |d| format!(", {d} d left"));
            (format!("Paired {} d ago{left}, {} calls", contact.age_days(now), contact.calls), None)
        };
        let status = label(&status, &["caption", "dim-label"]);
        widgets::set_tone(&status, tone);
        if tone.is_some() {
            status.remove_css_class("dim-label");
        }
        let cell = gtk::Box::new(gtk::Orientation::Vertical, 2);
        cell.set_margin_top(6);
        cell.set_margin_bottom(6);
        cell.set_margin_start(8);
        cell.set_margin_end(8);
        cell.append(&name);
        cell.append(&status);
        list.append(&cell);
    }
    if let Some(row) = app.selected.and_then(|i| list.row_at_index(i as i32)) {
        list.select_row(Some(&row));
    }
}

fn build_ui(application: &gtk::Application) {
    let provider = gtk::CssProvider::new();
    #[allow(deprecated)] // load_from_string needs GTK 4.12; this works everywhere.
    provider.load_from_data(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    // Built-in test: no calls unless every primitive and codec checks out.
    let selftest = samband_core::selftest();
    let failed: Vec<&str> = selftest.iter().filter(|l| !l.passed).map(|l| l.name.as_str()).collect();
    let selftest_failure = (!failed.is_empty()).then(|| format!("self-test failed: {}", failed.join(", ")));
    let selftest_note = if selftest_failure.is_none() { "self-test OK" } else { "SELF-TEST FAILED" };

    let app = Rc::new(RefCell::new(App::new(Store::open(), selftest_failure)));
    let station = app.borrow().station();
    {
        let mut app = app.borrow_mut();
        app.selected = (!app.contacts().is_empty()).then_some(0);
    }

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

    // ---- Contacts ----------------------------------------------------------
    let contacts = gtk::ListBox::new();
    contacts.set_selection_mode(gtk::SelectionMode::Single);
    contacts.set_vexpand(true);
    contacts.set_placeholder(Some(&{
        let hint = label("No contacts yet.\nUse Pair to add one.", &["dim-label"]);
        hint.set_margin_top(12);
        hint.set_margin_start(8);
        hint
    }));
    let contacts_scroll = gtk::ScrolledWindow::new();
    contacts_scroll.set_child(Some(&contacts));
    contacts_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let pair = gtk::Button::with_label("Pair…");
    let remove = gtk::Button::with_label("Remove");
    let contact_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    contact_buttons.set_homogeneous(true);
    contact_buttons.append(&pair);
    contact_buttons.append(&remove);
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 8);
    sidebar.set_size_request(230, -1);
    sidebar.set_margin_top(12);
    sidebar.set_margin_bottom(12);
    sidebar.set_margin_start(12);
    sidebar.append(&label("Contacts", &["heading"]));
    sidebar.append(&contacts_scroll);
    sidebar.append(&contact_buttons);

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
    duplex.set_active(station.duplex);
    let profile_names: Vec<String> = PROFILES
        .iter()
        .map(|p| format!("{}  {:.2} kbit/s", p.name.to_uppercase(), p.wire_bitrate() as f32 / 1000.0))
        .collect();
    let profile = gtk::DropDown::from_strings(&profile_names.iter().map(String::as_str).collect::<Vec<_>>());
    profile.set_tooltip_text(Some("Bitrate profile for what this station sends"));
    profile.set_selected(PROFILES.iter().position(|p| p.name == station.profile).unwrap_or(3) as u32);
    let auto_rate = gtk::ToggleButton::with_label("Auto");
    auto_rate.set_tooltip_text(Some(
        "Choose the profile from the peer's loss reports, never above the selected one",
    ));
    auto_rate.set_active(station.auto_rate);
    let tfs = gtk::ToggleButton::with_label("Constant Rate");
    tfs.set_tooltip_text(Some(
        "Send fixed-size packets at a fixed interval, also in silence, so an observer cannot see who talks when. Costs bandwidth.",
    ));
    tfs.set_active(station.tfs);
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

    // ---- Station settings --------------------------------------------------
    let form = gtk::Grid::new();
    form.set_row_spacing(6);
    form.set_column_spacing(12);
    form.set_margin_top(12);
    form.set_margin_bottom(12);
    form.set_margin_start(12);
    form.set_margin_end(12);
    let entry = |text: &str, hint: &str| {
        let e = gtk::Entry::new();
        e.set_text(text);
        e.set_placeholder_text(Some(hint));
        e.set_hexpand(true);
        e
    };
    let own_fingerprint = app
        .borrow()
        .store
        .as_ref()
        .map_or("unavailable".to_string(), |s| samband_panel::fingerprint(s.identity.public()));
    let own = label(&own_fingerprint, &["monospace"]);
    own.set_selectable(true);
    own.set_tooltip_text(Some("The start of this station's public key, as contacts see it"));
    let name = entry(&station.name, "What this station calls itself in pairing strings");
    let direct = entry(
        &station.direct.join(", "),
        "Optional; where others can reach this station directly: host or host:port",
    );
    let port = entry(&station.listen_port.to_string(), "UDP port to listen on (default 7927)");
    let first_relay = station.relays.first().cloned();
    let relay_address = entry(
        first_relay.as_ref().map_or("", |r| r.address.as_str()),
        "Optional; relay to register with: host or host:port (default port 7919)",
    );
    let relay_key = entry(first_relay.as_ref().map_or("", |r| r.key.as_str()), "The relay's public key");
    let call_in_secret = entry(
        &station.call_in_secret,
        "Optional; when set, callers must give the current code for this secret (base32)",
    );
    let generate_call_in = gtk::Button::with_label("Generate");
    generate_call_in.set_tooltip_text(Some(
        "Create a secret. Enter it in the caller's authenticator app or token as a time-based (TOTP) key.",
    ));
    let expiry = entry(&station.expiry_days.to_string(), "Days until a pairing expires; 0 for never");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    let zeroize = gtk::Button::with_label("Zeroize…");
    zeroize.add_css_class("destructive-action");
    zeroize.set_tooltip_text(Some("Destroy this station's key, settings and all contacts"));
    let error = label("", &["error"]);
    let rows: [(&str, &gtk::Widget, Option<&gtk::Widget>); 8] = [
        ("This station", own.upcast_ref(), None),
        ("Name", name.upcast_ref(), None),
        ("Direct addresses", direct.upcast_ref(), None),
        ("Listen port", port.upcast_ref(), None),
        ("Relay address", relay_address.upcast_ref(), None),
        ("Relay key", relay_key.upcast_ref(), None),
        ("Call-in secret", call_in_secret.upcast_ref(), Some(generate_call_in.upcast_ref())),
        ("Pairing lifetime (days)", expiry.upcast_ref(), None),
    ];
    for (row, (caption, widget, extra)) in rows.into_iter().enumerate() {
        form.attach(&label(caption, &["dim-label"]), 0, row as i32, 1, 1);
        form.attach(widget, 1, row as i32, if extra.is_some() { 1 } else { 2 }, 1);
        if let Some(extra) = extra {
            form.attach(extra, 2, row as i32, 1, 1);
        }
    }
    let form_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    form_buttons.set_halign(gtk::Align::End);
    form_buttons.append(&zeroize);
    form_buttons.append(&apply);
    form.attach(&error, 1, 8, 1, 1);
    form.attach(&form_buttons, 2, 8, 1, 1);
    let revealer = gtk::Revealer::new();
    revealer.set_child(Some(&form));

    let setup_toggle = gtk::ToggleButton::with_label("Setup");
    let header = gtk::HeaderBar::new();
    header.pack_end(&setup_toggle);

    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.append(&sidebar);
    content.set_hexpand(true);
    body.append(&content);
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&revealer);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    root.append(&body);
    root.append(&controls);

    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("Samband")
        .default_width(1240)
        .default_height(780)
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
    fill_contacts(&contacts, &app.borrow());
    let refresh_contacts: Rc<dyn Fn()> = {
        let (app, contacts) = (app.clone(), contacts.clone());
        Rc::new(move || fill_contacts(&contacts, &app.borrow()))
    };
    {
        let app = app.clone();
        contacts.connect_row_selected(move |_, row| {
            // try_borrow: refilling the list from inside a borrow also lands here.
            if let Ok(mut app) = app.try_borrow_mut() {
                app.selected = row.map(|r| r.index() as usize);
            }
        });
    }
    {
        let (app, window, refresh_contacts) = (app.clone(), window.clone(), refresh_contacts.clone());
        pair.connect_clicked(move |_| pairing::open(&window, app.clone(), refresh_contacts.clone()));
    }
    {
        let (app, refresh_contacts) = (app.clone(), refresh_contacts.clone());
        remove.connect_clicked(move |_| {
            {
                let mut app = app.borrow_mut();
                let Some(index) = app.selected else { return };
                let Some(store) = &mut app.store else { return };
                if index >= store.contacts.len() {
                    return;
                }
                store.contacts.remove(index);
                let _ = store.save();
                app.selected = None;
                // The listener must stop answering the removed contact.
                if !app.panel.link.is_secure() {
                    app.stop_then(Next::Restart);
                }
            }
            refresh_contacts();
        });
    }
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
            app.update_station(|s| s.duplex = toggle.is_active());
            app.send(Command::Duplex(toggle.is_active()));
        });
    }
    {
        let app = app.clone();
        profile.connect_selected_notify(move |dropdown| {
            let Some(chosen) = PROFILES.get(dropdown.selected() as usize) else { return };
            let mut app = app.borrow_mut();
            app.update_station(|s| s.profile = chosen.name.to_string());
            app.send(Command::Rate(app.rate()));
        });
    }
    {
        let app = app.clone();
        auto_rate.connect_toggled(move |toggle| {
            let mut app = app.borrow_mut();
            app.update_station(|s| s.auto_rate = toggle.is_active());
            app.send(Command::Rate(app.rate()));
        });
    }
    {
        let app = app.clone();
        tfs.connect_toggled(move |toggle| {
            let mut app = app.borrow_mut();
            app.update_station(|s| s.tfs = toggle.is_active());
            app.send(Command::Tfs(toggle.is_active()));
        });
    }
    {
        let revealer = revealer.clone();
        setup_toggle.connect_toggled(move |toggle| revealer.set_reveal_child(toggle.is_active()));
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
        let (app, error, setup_toggle, refresh_contacts) =
            (app.clone(), error.clone(), setup_toggle.clone(), refresh_contacts.clone());
        apply.connect_clicked(move |_| {
            // Check everything before changing anything.
            let checked = (|| -> Result<_, String> {
                let listen_port: u16 =
                    port.text().trim().parse().map_err(|_| "the listen port must be a number from 1 to 65535")?;
                let expiry_days: u32 =
                    expiry.text().trim().parse().map_err(|_| "the pairing lifetime must be a number of days")?;
                let relays = match relay_address.text().trim() {
                    "" => Vec::new(),
                    address => {
                        let key = parse_key(&relay_key.text()).ok_or("the relay key is not valid")?;
                        vec![Relay { address: address.to_string(), key: base32::encode(&key) }]
                    }
                };
                let secret = call_in_secret.text().trim().to_string();
                if !secret.is_empty() && base32::decode(&secret).is_none_or(|s| s.len() < 10) {
                    return Err("the call-in secret must be base32, at least 16 characters".into());
                }
                let direct: Vec<String> =
                    direct.text().split(',').map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).collect();
                Ok((listen_port, expiry_days, relays, secret, direct))
            })();
            let (listen_port, expiry_days, relays, secret, direct) = match checked {
                Ok(values) => values,
                Err(e) => return error.set_text(&e),
            };
            {
                let mut app = app.borrow_mut();
                // Keep the used-code memory unless the secret changed.
                let new_secret = secret != app.station().call_in_secret;
                app.update_station(|s| {
                    s.name = name.text().trim().to_string();
                    s.direct = direct;
                    s.listen_port = listen_port;
                    s.relays = relays;
                    s.call_in_secret = secret;
                    s.expiry_days = expiry_days;
                });
                if new_secret {
                    app.renew_call_in();
                }
                if app.panel.link.is_secure() {
                    error.set_text("Saved; takes effect after the current call.");
                } else {
                    error.set_text("");
                    app.stop_then(Next::Restart);
                    setup_toggle.set_active(false);
                }
            }
            refresh_contacts();
        });
    }
    {
        let (app, window, refresh_contacts) = (app.clone(), window.clone(), refresh_contacts.clone());
        zeroize.connect_clicked(move |_| {
            let dialog = gtk::AlertDialog::builder()
                .modal(true)
                .message("Zeroize this station?")
                .detail(
                    "This destroys the station's key, its settings and every contact, now. It cannot be undone. \
                     Contacts will have to pair with a new key.",
                )
                .buttons(["Cancel", "Zeroize"])
                .cancel_button(0)
                .default_button(0)
                .build();
            let (app, refresh_contacts) = (app.clone(), refresh_contacts.clone());
            dialog.choose(Some(&window), gio::Cancellable::NONE, move |choice| {
                if choice == Ok(1) {
                    // Two statements: the borrow must end before the next one.
                    let result = app.borrow_mut().zeroize();
                    if let Err(e) = result {
                        app.borrow_mut().panel.remark(format!("zeroize incomplete: {e}"));
                    }
                    refresh_contacts();
                }
            });
        });
    }
    {
        // Regular tick: take in engine reports and show them.
        let app = app.clone();
        glib::timeout_add_local(UI_TICK, move || {
            let pumped = app.borrow_mut().pump();
            if let Some((peer_duplex, peer_tfs)) = pumped.mode {
                // Updates the settings through the toggles' own handlers.
                duplex.set_active(peer_duplex);
                tfs.set_active(peer_tfs);
            }
            if pumped.contacts_changed {
                refresh_contacts();
            }
            let app = app.borrow();
            ui.refresh(&app);
            remove.set_sensitive(app.selected.is_some());
            glib::ControlFlow::Continue
        });
    }

    // `samband-gtk --call` calls the first contact at once instead of
    // standing by.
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
