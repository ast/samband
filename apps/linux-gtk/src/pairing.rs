//! The pairing dialog: show this station's pairing string (as text and QR
//! code) and take in the other station's.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::gdk;
use samband_proto::Identity;

use crate::app::{App, Next};
use crate::widgets::label;

/// Draw `text` as a QR code. Always dark on white with a quiet zone, whatever
/// the theme, because that is what scanners expect.
fn draw_qr(cr: &gtk::cairo::Context, width: f64, height: f64, text: &str) {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else { return };
    let modules = code.width();
    let quiet = 4;
    let size = width.min(height);
    let cell = (size / (modules + 2 * quiet) as f64).floor().max(1.0);
    let side = cell * (modules + 2 * quiet) as f64;
    let (left, top) = ((width - side) / 2.0, (height - side) / 2.0);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.rectangle(left, top, side, side);
    let _ = cr.fill();
    cr.set_source_rgb(0.0, 0.0, 0.0);
    for (i, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = ((i % modules + quiet) as f64, (i / modules + quiet) as f64);
            cr.rectangle(left + x * cell, top + y * cell, cell, cell);
        }
    }
    let _ = cr.fill();
}

/// Puts a string (or nothing) on show under a heading.
type Show = Rc<dyn Fn(Option<String>, &str)>;

/// Open the dialog. `changed` runs after a contact was added or updated.
pub fn open(parent: &gtk::ApplicationWindow, app: Rc<RefCell<App>>, changed: Rc<dyn Fn()>) {
    // The string currently on show.
    let shown: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let intro = label(
        "Pairing gives two stations each other's key and a shared secret. Give your string to the other \
         station and enter theirs here. The string contains the secret: exchange it in person, or over a \
         channel you trust.",
        &[],
    );
    intro.set_wrap(true);
    intro.set_max_width_chars(60);

    let heading = label("", &["heading"]);
    let text = label("", &["monospace", "caption"]);
    text.set_wrap(true);
    text.set_wrap_mode(gtk::pango::WrapMode::Char);
    text.set_max_width_chars(60);
    text.set_selectable(true);
    let qr = gtk::DrawingArea::new();
    qr.set_content_width(300);
    qr.set_content_height(300);
    {
        let shown = shown.clone();
        qr.set_draw_func(move |_, cr, width, height| {
            if let Some(string) = shown.borrow().as_deref() {
                draw_qr(cr, f64::from(width), f64::from(height), string);
            }
        });
    }
    let new_string = gtk::Button::with_label("New Pairing String");
    let copy = gtk::Button::with_label("Copy");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.append(&new_string);
    buttons.append(&copy);

    let theirs = gtk::Entry::new();
    theirs.set_placeholder_text(Some("Paste the other station's string (samband:…)"));
    theirs.set_hexpand(true);
    let add = gtk::Button::with_label("Add");
    add.add_css_class("suggested-action");
    let entry_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    entry_row.append(&theirs);
    entry_row.append(&add);
    let status = label("", &[]);
    status.set_wrap(true);
    status.set_max_width_chars(60);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    for widget in [
        intro.upcast_ref::<gtk::Widget>(),
        heading.upcast_ref(),
        qr.upcast_ref(),
        text.upcast_ref(),
        buttons.upcast_ref(),
        gtk::Separator::new(gtk::Orientation::Horizontal).upcast_ref(),
        entry_row.upcast_ref(),
        status.upcast_ref(),
    ] {
        content.append(widget);
    }

    let dialog = gtk::Window::builder()
        .title("Pair with a Station")
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .child(&content)
        .build();

    // Put a string (or nothing) on show.
    let show: Show = {
        let (shown, heading, text, qr, copy) = (shown.clone(), heading.clone(), text.clone(), qr.clone(), copy.clone());
        Rc::new(move |string: Option<String>, title: &str| {
            heading.set_text(title);
            text.set_text(string.as_deref().unwrap_or(""));
            qr.set_visible(string.is_some());
            copy.set_sensitive(string.is_some());
            *shown.borrow_mut() = string;
            qr.queue_draw();
        })
    };

    // Start with the string for the selected contact, if it is paired.
    {
        let app = app.borrow();
        let selected = app.selected.and_then(|i| app.contacts().get(i));
        match (selected.and_then(|c| c.secret().map(|s| (c, s))), &app.store) {
            (Some((contact, secret)), Some(store)) => show(
                Some(store.address(Some(secret)).to_string()),
                &format!("This station's string for {}", contact.name),
            ),
            _ => show(None, "Start with New Pairing String, or add the other station's string below."),
        }
    }

    {
        let (app, show) = (app.clone(), show.clone());
        new_string.connect_clicked(move |_| {
            let app = app.borrow();
            // A fresh X25519 private key is 32 uniformly random bytes.
            let (Some(store), Ok(random)) = (&app.store, Identity::generate()) else { return };
            show(
                Some(store.address(Some(*random.secret())).to_string()),
                "Give this string to the other station, then add theirs below",
            );
        });
    }
    {
        let shown = shown.clone();
        copy.connect_clicked(move |_| {
            if let (Some(string), Some(display)) = (shown.borrow().as_deref(), gdk::Display::default()) {
                display.clipboard().set_text(string);
            }
        });
    }
    {
        let import = move || {
            let pasted = theirs.text();
            let outcome = {
                let mut app = app.borrow_mut();
                let Some(store) = &mut app.store else { return };
                store.import(&pasted).map(|imported| {
                    let contact = &store.contacts[imported.index];
                    let reply = contact.secret().map(|secret| store.address(Some(secret)).to_string());
                    (imported, contact.name.clone(), reply)
                })
            };
            match outcome {
                Err(e) => status.set_text(&format!("Not added: {e}.")),
                Ok((imported, name, reply)) => {
                    theirs.set_text("");
                    let mut app_mut = app.borrow_mut();
                    app_mut.selected = Some(imported.index);
                    // The listener has to learn about the new contact.
                    if !app_mut.panel.link.is_secure() {
                        app_mut.stop_then(Next::Restart);
                    }
                    drop(app_mut);
                    let verb = if imported.created { "Added" } else { "Updated" };
                    if imported.paired {
                        status.set_text(&format!(
                            "{verb} {name}, paired. If {name} does not have this station's string yet, it is shown above."
                        ));
                        show(reply, &format!("This station's string for {name}"));
                    } else {
                        status.set_text(&format!(
                            "{verb} {name} without a pairing secret. Calls work, but pairing with a secret is stronger."
                        ));
                    }
                    changed();
                }
            }
        };
        let import = Rc::new(import);
        let on_click = import.clone();
        add.connect_clicked(move |_| on_click());
        // Enter in the field does the same as the button.
        let entry = entry_row.first_child().and_downcast::<gtk::Entry>();
        if let Some(entry) = entry {
            entry.connect_activate(move |_| import());
        }
    }
    dialog.present();
}
