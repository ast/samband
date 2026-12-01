//! The two instruments GTK has no widget for: the history graphs and the
//! packet strip. Drawn with cairo in colours derived from the theme's text
//! colour, so they follow light and dark themes.

use cairo::{Context, FontSlant, FontWeight};
use samband_core::PacketMark;
use samband_panel::{Link, Panel, STRIP_PACKETS, Series};

pub type Rgb = (f64, f64, f64);

// Accent colours from the GNOME palette; legible on light and dark.
/// Everything we send, on every instrument.
pub const TX: Rgb = (0.902, 0.380, 0.000);
/// Everything we receive.
pub const RX: Rgb = (0.208, 0.518, 0.894);
const LOST: Rgb = (0.878, 0.106, 0.141);
const REORDERED: Rgb = (0.898, 0.647, 0.039);
const REJECTED: Rgb = (0.569, 0.255, 0.675);

const GAP: f64 = 12.0;

/// Colours taken from the widget being drawn on.
#[derive(Clone, Copy)]
pub struct Theme {
    /// The theme's text colour.
    pub text: Rgb,
}

struct Pen<'a> {
    cr: &'a Context,
    theme: Theme,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Pen<'_> {
    fn color(&self, c: Rgb, alpha: f64) {
        self.cr.set_source_rgba(c.0, c.1, c.2, alpha);
    }

    /// The text colour at reduced strength, for secondary marks.
    fn ink(&self, alpha: f64) {
        self.color(self.theme.text, alpha);
    }

    fn fill(&self, r: Rect) {
        self.cr.rectangle(r.x, r.y, r.w, r.h);
        let _ = self.cr.fill();
    }

    fn font(&self, size: f64, bold: bool) {
        let weight = if bold { FontWeight::Bold } else { FontWeight::Normal };
        self.cr.select_font_face("sans-serif", FontSlant::Normal, weight);
        self.cr.set_font_size(size);
    }

    fn width(&self, s: &str) -> f64 {
        self.cr.text_extents(s).map_or(0.0, |e| e.x_advance())
    }

    fn text(&self, x: f64, y: f64, s: &str) {
        self.cr.move_to(x, y);
        let _ = self.cr.show_text(s);
    }
}

fn mark_color(mark: PacketMark) -> Rgb {
    match mark {
        PacketMark::Received => RX,
        PacketMark::Lost => LOST,
        PacketMark::Reordered => REORDERED,
        PacketMark::Rejected => REJECTED,
    }
}

/// The most recent incoming packets as one bar each, newest at the right.
/// Lost packets are also shorter, so colour is not the only cue.
pub fn strip(cr: &Context, width: f64, height: f64, panel: &Panel, theme: Theme) {
    let pen = Pen { cr, theme };
    let legend_h = 18.0;

    pen.font(11.0, false);
    let mut x = width;
    for (name, mark) in [
        ("rejected", PacketMark::Rejected),
        ("reordered", PacketMark::Reordered),
        ("lost", PacketMark::Lost),
        ("received", PacketMark::Received),
    ] {
        x -= pen.width(name);
        pen.ink(0.7);
        pen.text(x, 11.0, name);
        x -= 13.0;
        pen.color(mark_color(mark), 1.0);
        pen.fill(Rect { x, y: 2.0, w: 9.0, h: 9.0 });
        x -= 14.0;
    }
    pen.ink(0.7);
    pen.text(0.0, 11.0, "newest at right");

    let lane = Rect { x: 0.0, y: legend_h, w: width, h: height - legend_h };
    pen.ink(0.07);
    pen.fill(lane);
    let slot = lane.w / STRIP_PACKETS as f64;
    let offset = STRIP_PACKETS - panel.strip.len();
    for (i, &mark) in panel.strip.iter().enumerate() {
        let x = lane.x + (offset + i) as f64 * slot;
        let w = (slot - 1.0).max(1.0);
        pen.color(mark_color(mark), 1.0);
        pen.fill(match mark {
            PacketMark::Lost => Rect { x, y: lane.y + lane.h * 0.55, w, h: lane.h * 0.45 },
            _ => Rect { x, y: lane.y, w, h: lane.h },
        });
    }
}

/// Smallest "round" number (1, 2 or 5 times a power of ten) not below `v`.
fn nice_ceiling(v: f32) -> f32 {
    let mut step = 1e-2f32;
    loop {
        for m in [1.0, 2.0, 5.0] {
            if m * step >= v {
                return m * step;
            }
        }
        step *= 10.0;
    }
}

fn graph(pen: &Pen, r: Rect, title: &str, unit: &str, floor: f32, lines: &[(&Series, Rgb, &str)], live: bool) {
    // Title on the left, current readings on the right in the series colour.
    pen.font(12.0, true);
    pen.ink(0.85);
    pen.text(r.x, r.y + 12.0, title);
    let mut x = r.x + r.w;
    for (series, color, name) in lines.iter().rev() {
        let reading = series.last().filter(|_| live).map_or("–".to_string(), |v| {
            if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") }
        });
        let label = if name.is_empty() { reading } else { format!("{name} {reading}") };
        pen.font(11.0, true);
        x -= pen.width(&label);
        pen.color(*color, 1.0);
        pen.text(x, r.y + 12.0, &label);
        x -= 12.0;
    }

    let plot = Rect { x: r.x, y: r.y + 22.0, w: r.w, h: r.h - 40.0 };
    let top = nice_ceiling(lines.iter().map(|(s, ..)| s.max()).fold(floor, f32::max));
    pen.cr.set_line_width(1.0);
    for frac in [0.0, 0.5, 1.0] {
        let y = (plot.y + plot.h * (1.0 - frac)).round() + 0.5;
        pen.ink(if frac == 0.0 { 0.35 } else { 0.12 });
        pen.cr.move_to(plot.x, y);
        pen.cr.line_to(plot.x + plot.w, y);
        let _ = pen.cr.stroke();
    }
    let digits = if top >= 10.0 { 0 } else if top >= 1.0 { 1 } else { 2 };
    pen.font(10.0, false);
    pen.ink(0.6);
    pen.text(plot.x, r.y + r.h - 4.0, &format!("0 – {top:.digits$} {unit}, last 60 s"));

    pen.cr.set_line_width(1.5);
    for (series, color, _) in lines {
        let n = series.capacity().max(2);
        let offset = n - series.iter().len();
        pen.color(*color, 1.0);
        for (i, v) in series.iter().enumerate() {
            let x = plot.x + plot.w * (offset + i) as f64 / (n - 1) as f64;
            let y = plot.y + plot.h * (1.0 - f64::from((v / top).clamp(0.0, 1.0)));
            if i == 0 {
                pen.cr.move_to(x, y);
            } else {
                pen.cr.line_to(x, y);
            }
        }
        let _ = pen.cr.stroke();
    }
}

/// Four histories side by side: wire rate, loss, delay, playout buffer.
pub fn graphs(cr: &Context, width: f64, height: f64, panel: &Panel, theme: Theme) {
    let pen = Pen { cr, theme };
    let live = panel.link == Link::InCall;
    let text = theme.text;
    let w = (width - 3.0 * 2.0 * GAP) / 4.0;
    let cell = |i: usize| Rect { x: i as f64 * (w + 2.0 * GAP), y: 0.0, w, h: height };
    graph(&pen, cell(0), "Wire rate", "kbit/s", 2.0, &[(&panel.tx_kbps, TX, "sent"), (&panel.rx_kbps, RX, "received")], live);
    graph(&pen, cell(1), "Packet loss", "%", 10.0, &[(&panel.peer_loss, TX, "at peer"), (&panel.loss, RX, "here")], live);
    graph(&pen, cell(2), "Delay", "ms", 50.0, &[(&panel.rtt_ms, text, "round trip"), (&panel.jitter_ms, RX, "jitter")], live);
    graph(&pen, cell(3), "Playout buffer", "ms", 200.0, &[(&panel.buffer_ms, RX, "")], live);
}
