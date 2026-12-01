//! Small helpers for building the window from stock widgets.

use gtk::prelude::*;

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    for class in classes {
        label.add_css_class(class);
    }
    label
}

pub fn framed(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Frame {
    child.set_margin_top(8);
    child.set_margin_bottom(10);
    child.set_margin_start(12);
    child.set_margin_end(12);
    let frame = gtk::Frame::new(Some(title));
    frame.set_child(Some(child));
    frame
}

/// Give a widget one of the theme's semantic colours, or none.
pub fn set_tone(widget: &impl IsA<gtk::Widget>, tone: Option<&str>) {
    for class in ["success", "warning", "error"] {
        if Some(class) == tone {
            widget.add_css_class(class);
        } else {
            widget.remove_css_class(class);
        }
    }
}

/// A caption above a large value, as used for the link figures.
pub fn tile(grid: &gtk::Grid, column: i32, row: i32, caption: &str) -> gtk::Label {
    let cell = gtk::Box::new(gtk::Orientation::Vertical, 0);
    cell.set_hexpand(true);
    cell.append(&label(caption, &["caption", "dim-label"]));
    let value = label("–", &["title-3", "numeric"]);
    cell.append(&value);
    grid.attach(&cell, column, row, 1, 1);
    value
}

