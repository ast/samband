//! Draws the instrument panel with cairo. Pure function of the view model,
//! so it renders the same to a window or to an image.

use std::time::Duration;

use cairo::{Context, FontSlant, FontWeight};
use samband_core::PacketMark;
use samband_panel::{Link, METER_FLOOR_DB, Panel, STRIP_PACKETS, Series, Severity, fingerprint};

type Rgb = (f64, f64, f64);

const BACKGROUND: Rgb = (0.071, 0.082, 0.094);
const FACE: Rgb = (0.106, 0.122, 0.141);
const BEZEL: Rgb = (0.200, 0.227, 0.259);
const TEXT: Rgb = (0.820, 0.855, 0.890);
const DIM: Rgb = (0.470, 0.525, 0.580);
const GREEN: Rgb = (0.239, 0.863, 0.518);
const AMBER: Rgb = (1.000, 0.690, 0.000);
const RED: Rgb = (1.000, 0.302, 0.302);
const MAGENTA: Rgb = (0.910, 0.380, 0.870);
const UNLIT: Rgb = (0.165, 0.188, 0.212);
/// Everything we send is drawn in this colour, everything we receive in the
/// other, on every instrument.
const TX: Rgb = (1.000, 0.690, 0.000);
const RX: Rgb = (0.290, 0.780, 0.900);

const PAD: f64 = 12.0;
const SUITE: &str = "Noise IKpsk2 / X25519 / ChaCha20-Poly1305 / BLAKE2s";

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn inset(self, d: f64) -> Rect {
        Rect { x: self.x + d, y: self.y + d, w: self.w - 2.0 * d, h: self.h - 2.0 * d }
    }

    /// Split into `n` columns with a gap, returning column `i`.
    fn column(self, i: usize, n: usize, gap: f64) -> Rect {
        let w = (self.w - gap * (n as f64 - 1.0)) / n as f64;
        Rect { x: self.x + i as f64 * (w + gap), w, ..self }
    }
}

/// Thin wrapper that ignores cairo's per-call status; a failed surface just
/// draws nothing.
struct Pen<'a> {
    cr: &'a Context,
}

impl Pen<'_> {
    fn color(&self, c: Rgb) {
        self.cr.set_source_rgb(c.0, c.1, c.2);
    }

    fn fill_rect(&self, r: Rect, c: Rgb) {
        self.color(c);
        self.cr.rectangle(r.x, r.y, r.w, r.h);
        let _ = self.cr.fill();
    }

    fn frame(&self, r: Rect) {
        self.fill_rect(r, FACE);
        self.color(BEZEL);
        self.cr.set_line_width(1.0);
        self.cr.rectangle(r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0);
        let _ = self.cr.stroke();
    }

    fn font(&self, size: f64, bold: bool) {
        let weight = if bold { FontWeight::Bold } else { FontWeight::Normal };
        self.cr.select_font_face("monospace", FontSlant::Normal, weight);
        self.cr.set_font_size(size);
    }

    fn width(&self, s: &str) -> f64 {
        self.cr.text_extents(s).map_or(0.0, |e| e.x_advance())
    }

    /// Text with its baseline at `y`, left edge at `x`.
    fn text(&self, x: f64, y: f64, size: f64, bold: bool, c: Rgb, s: &str) {
        self.font(size, bold);
        self.color(c);
        self.cr.move_to(x, y);
        let _ = self.cr.show_text(s);
    }

    fn text_right(&self, right: f64, y: f64, size: f64, bold: bool, c: Rgb, s: &str) {
        self.font(size, bold);
        self.text(right - self.width(s), y, size, bold, c, s);
    }

    fn text_centered(&self, r: Rect, size: f64, bold: bool, c: Rgb, s: &str) {
        self.font(size, bold);
        let x = r.x + (r.w - self.width(s)) / 2.0;
        self.text(x, r.y + r.h / 2.0 + size * 0.36, size, bold, c, s);
    }

    /// Text cut with an ellipsis so it fits `max_width`.
    fn text_fitted(&self, x: f64, y: f64, max_width: f64, size: f64, c: Rgb, s: &str) {
        self.font(size, false);
        if self.width(s) <= max_width {
            return self.text(x, y, size, false, c, s);
        }
        let mut cut: String = s.to_string();
        while !cut.is_empty() && self.width(&format!("{cut}...")) > max_width {
            cut.pop();
        }
        self.text(x, y, size, false, c, &format!("{cut}..."));
    }
}

/// Draw the whole panel into a `width` by `height` area. `blink` alternates
/// about twice a second and drives the flashing of attention states.
pub fn draw(cr: &Context, width: f64, height: f64, panel: &Panel, blink: bool) {
    let pen = Pen { cr };
    pen.fill_rect(Rect { x: 0.0, y: 0.0, w: width, h: height }, BACKGROUND);

    let inner_w = width - 2.0 * PAD;
    let (status_h, meter_h, strip_h, log_h, diagnosis_h) = (92.0, 104.0, 52.0, 74.0, 40.0);
    let fixed = status_h + meter_h + strip_h + log_h + diagnosis_h + 7.0 * PAD;
    let graphs_h = (height - fixed).max(80.0);
    let mut y = PAD;
    let mut band = |h: f64| {
        let r = Rect { x: PAD, y, w: inner_w, h };
        y += h + PAD;
        r
    };
    let status_band = band(status_h);
    let meter_band = band(meter_h);
    let strip_band = band(strip_h);
    let graph_band = band(graphs_h);
    let log_band = band(log_h);
    let diagnosis_band = band(diagnosis_h);

    status(&pen, status_band, panel, blink);
    meters(&pen, Rect { w: inner_w * 0.42, ..meter_band }, panel);
    tiles(&pen, Rect { x: PAD + inner_w * 0.42 + PAD, w: inner_w * 0.58 - PAD, ..meter_band }, panel);
    strip(&pen, strip_band, panel);
    graphs(&pen, graph_band, panel);
    log(&pen, log_band, panel);
    diagnosis(&pen, diagnosis_band, panel, blink);
}

fn lamp_color(link: &Link, blink: bool) -> (Rgb, Rgb) {
    let dark_text = (0.05, 0.06, 0.07);
    match link {
        Link::Secure | Link::InCall => (GREEN, dark_text),
        Link::Ringing | Link::Calling { .. } | Link::Registering => {
            if blink { (AMBER, dark_text) } else { (UNLIT, AMBER) }
        }
        Link::Standby => (UNLIT, GREEN),
        Link::Failed(_) => (RED, dark_text),
        Link::Idle | Link::Ended(_) => (UNLIT, DIM),
    }
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn status(pen: &Pen, r: Rect, panel: &Panel, blink: bool) {
    pen.frame(r);
    let lamp = Rect { x: r.x + 10.0, y: r.y + 10.0, w: 210.0, h: r.h - 20.0 };
    let (fill, ink) = lamp_color(&panel.link, blink);
    pen.fill_rect(lamp, fill);
    pen.text_centered(lamp, 26.0, true, ink, panel.link.label());

    let x = lamp.x + lamp.w + 18.0;
    let label = |row: f64, name: &str, value: &str, c: Rgb| {
        let y = r.y + 28.0 + row * 24.0;
        pen.text(x, y, 12.0, false, DIM, name);
        pen.text_fitted(x + 64.0, y, r.x + r.w - 170.0 - (x + 64.0), 14.0, c, value);
    };
    let peer = panel.peer.as_ref().map_or("-- not set --".to_string(), fingerprint);
    let trust = if panel.peer.is_none() {
        ""
    } else if panel.paired {
        "   PAIRED (PSK)"
    } else {
        "   KEY ONLY, NO PSK"
    };
    let authenticated = panel.link.is_secure();
    label(0.0, "PEER", &format!("{peer}{trust}"), if authenticated { GREEN } else { TEXT });
    let session = panel.session_id.map_or(String::new(), |id| {
        format!("   SESSION {}", id.iter().map(|b| format!("{b:02x}")).collect::<String>())
    });
    let route = if panel.route.is_empty() { "--" } else { &panel.route };
    label(1.0, "ROUTE", &format!("{route}{session}"), TEXT);
    label(2.0, "SUITE", SUITE, if authenticated { TEXT } else { DIM });

    // Right edge: clock, mode, activity lamps.
    let right = r.x + r.w - 12.0;
    let stats = panel.stats.as_ref().filter(|_| panel.link == Link::InCall);
    let time = stats.map_or("--:--:--".to_string(), |s| clock(s.elapsed));
    pen.text_right(right, r.y + 30.0, 20.0, true, TEXT, &time);
    let mode = stats.map_or("", |s| if s.duplex { "DUPLEX" } else { "SIMPLEX" });
    pen.text_right(right, r.y + 52.0, 12.0, false, DIM, mode);
    let activity = |i: f64, name: &str, on: bool, c: Rgb| {
        let box_ = Rect { x: right - 44.0 - i * 54.0, y: r.y + r.h - 30.0, w: 44.0, h: 20.0 };
        pen.fill_rect(box_, if on { c } else { UNLIT });
        pen.text_centered(box_, 12.0, true, if on { (0.05, 0.06, 0.07) } else { DIM }, name);
    };
    activity(1.0, "TX", stats.is_some_and(|s| s.transmitting), TX);
    activity(0.0, "RX", stats.is_some_and(|s| s.receiving), RX);
}

fn meters(pen: &Pen, r: Rect, panel: &Panel) {
    pen.frame(r);
    let rows = [("MIC", &panel.mic, TX), ("SPK", &panel.speaker, RX)];
    let bar_x = r.x + 52.0;
    let bar_w = r.w - 52.0 - 62.0;
    let x_of = |db: f32| bar_x + bar_w * f64::from((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0);
    for (i, (name, meter, color)) in rows.into_iter().enumerate() {
        let y = r.y + 14.0 + i as f64 * 34.0;
        pen.text(r.x + 12.0, y + 15.0, 13.0, true, color, name);
        let bar = Rect { x: bar_x, y, w: bar_w, h: 20.0 };
        pen.fill_rect(bar, UNLIT);
        // Lit part, coloured by zone: normal, hot, clipping.
        let level = x_of(meter.db);
        for (from, to, c) in [(METER_FLOOR_DB, -12.0, GREEN), (-12.0, -3.0, AMBER), (-3.0, 0.0, RED)] {
            let (a, b) = (x_of(from), x_of(to).min(level));
            if b > a {
                pen.fill_rect(Rect { x: a, y, w: b - a, h: 20.0 }, c);
            }
        }
        let reading = if meter.db <= METER_FLOOR_DB { "  --".to_string() } else { format!("{:4.0}", meter.db) };
        let c = if meter.clipped { RED } else { TEXT };
        pen.text(bar_x + bar_w + 8.0, y + 15.0, 13.0, meter.clipped, c, &reading);
    }
    // Shared scale under both bars.
    let y = r.y + 14.0 + 2.0 * 34.0;
    for db in [-60.0f32, -48.0, -36.0, -24.0, -12.0, -3.0] {
        let x = x_of(db);
        pen.fill_rect(Rect { x, y: y - 6.0, w: 1.0, h: 5.0 }, DIM);
        pen.text(x - 8.0, y + 12.0, 10.0, false, DIM, &format!("{db:.0}"));
    }
    pen.text(bar_x + bar_w + 8.0, y + 12.0, 10.0, false, DIM, "dBFS");
}

fn tiles(pen: &Pen, r: Rect, panel: &Panel) {
    pen.frame(r);
    let stats = panel.stats.as_ref().filter(|_| panel.link == Link::InCall);
    let value = |series: &Series, digits: usize| {
        series.last().filter(|_| stats.is_some()).map_or("--".to_string(), |v| format!("{v:.digits$}"))
    };
    let loss_color = |v: Option<f32>| match v {
        Some(v) if v >= 20.0 => RED,
        Some(v) if v >= 5.0 => AMBER,
        _ => TEXT,
    };
    let cells: [(&str, String, &str, Rgb); 8] = [
        ("TX RATE", value(&panel.tx_kbps, 2), "kbit/s", TX),
        ("RX RATE", value(&panel.rx_kbps, 2), "kbit/s", RX),
        ("RX LOSS", value(&panel.loss, 0), "%", loss_color(panel.loss.last())),
        ("PEER LOSS", value(&panel.peer_loss, 0), "%", loss_color(panel.peer_loss.last())),
        ("PROFILE", stats.map_or("--".to_string(), |s| s.profile.to_uppercase()), "", TX),
        (
            "ROUND TRIP",
            stats.and_then(|s| s.rtt_ms).map_or("--".to_string(), |v| format!("{v:.0}")),
            "ms",
            TEXT,
        ),
        ("JITTER", value(&panel.jitter_ms, 0), "ms", TEXT),
        ("BUFFER", value(&panel.buffer_ms, 0), "ms", TEXT),
    ];
    let inner = r.inset(8.0);
    for (i, (name, text, unit, color)) in cells.into_iter().enumerate() {
        let cell = Rect { y: inner.y + (i / 4) as f64 * (inner.h / 2.0), h: inner.h / 2.0, ..inner }
            .column(i % 4, 4, 8.0);
        pen.text(cell.x + 4.0, cell.y + 13.0, 10.0, false, DIM, name);
        pen.text(cell.x + 4.0, cell.y + 36.0, 20.0, true, color, &text);
        pen.font(20.0, true);
        let after = cell.x + 4.0 + pen.width(&text) + 5.0;
        pen.text(after, cell.y + 36.0, 10.0, false, DIM, unit);
    }
}

fn mark_color(mark: PacketMark) -> Rgb {
    match mark {
        PacketMark::Received => RX,
        PacketMark::Lost => RED,
        PacketMark::Reordered => AMBER,
        PacketMark::Rejected => MAGENTA,
    }
}

fn strip(pen: &Pen, r: Rect, panel: &Panel) {
    pen.frame(r);
    pen.text(r.x + 12.0, r.y + 16.0, 10.0, false, DIM, "RX PACKETS, NEWEST RIGHT");
    // Legend: colour and position both carry the meaning (lost packets are
    // short and sit low).
    let mut x = r.x + r.w - 12.0;
    for (name, mark) in [
        ("REJECTED", PacketMark::Rejected),
        ("REORDERED", PacketMark::Reordered),
        ("LOST", PacketMark::Lost),
        ("OK", PacketMark::Received),
    ] {
        pen.font(10.0, false);
        x -= pen.width(name);
        pen.text(x, r.y + 16.0, 10.0, false, DIM, name);
        x -= 12.0;
        pen.fill_rect(Rect { x, y: r.y + 8.0, w: 8.0, h: 8.0 }, mark_color(mark));
        x -= 14.0;
    }
    let lane = Rect { x: r.x + 12.0, y: r.y + 24.0, w: r.w - 24.0, h: r.h - 32.0 };
    pen.fill_rect(lane, UNLIT);
    let slot = lane.w / STRIP_PACKETS as f64;
    let offset = STRIP_PACKETS - panel.strip.len();
    for (i, &mark) in panel.strip.iter().enumerate() {
        let x = lane.x + (offset + i) as f64 * slot;
        let bar = match mark {
            PacketMark::Lost => Rect { x, y: lane.y + lane.h * 0.55, w: (slot - 1.0).max(1.0), h: lane.h * 0.45 },
            _ => Rect { x, y: lane.y, w: (slot - 1.0).max(1.0), h: lane.h },
        };
        pen.fill_rect(bar, mark_color(mark));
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
    pen.frame(r);
    pen.text(r.x + 10.0, r.y + 16.0, 10.0, false, DIM, title);
    let mut x = r.x + r.w - 10.0;
    for (series, color, name) in lines.iter().rev() {
        let reading = series.last().filter(|_| live).map_or("--".to_string(), |v| {
            if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") }
        });
        let label = if name.is_empty() { reading } else { format!("{name} {reading}") };
        pen.font(11.0, true);
        x -= pen.width(&label);
        pen.text(x, r.y + 16.0, 11.0, true, *color, &label);
        x -= 12.0;
    }
    let plot = Rect { x: r.x + 10.0, y: r.y + 26.0, w: r.w - 20.0, h: r.h - 44.0 };
    let top = nice_ceiling(lines.iter().map(|(s, ..)| s.max()).fold(floor, f32::max));
    // Baseline, mid line and scale.
    for frac in [0.0, 0.5, 1.0] {
        let y = (plot.y + plot.h * (1.0 - frac)).round() + 0.5;
        pen.color(BEZEL);
        pen.cr.set_line_width(1.0);
        pen.cr.move_to(plot.x, y);
        pen.cr.line_to(plot.x + plot.w, y);
        let _ = pen.cr.stroke();
    }
    let digits = if top >= 10.0 { 0 } else if top >= 1.0 { 1 } else { 2 };
    let top_label = format!("{top:.digits$} {unit}");
    pen.text(plot.x, r.y + r.h - 6.0, 10.0, false, DIM, &format!("0 to {top_label}, last 60 s"));

    for (series, color, _) in lines {
        let n = series.capacity().max(2);
        let offset = n - series.iter().len();
        pen.color(*color);
        pen.cr.set_line_width(1.5);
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

fn graphs(pen: &Pen, r: Rect, panel: &Panel) {
    let live = panel.link == Link::InCall;
    let cell = |i| r.column(i, 4, PAD);
    graph(pen, cell(0), "WIRE RATE", "kbit/s", 2.0, &[(&panel.tx_kbps, TX, "TX"), (&panel.rx_kbps, RX, "RX")], live);
    graph(pen, cell(1), "PACKET LOSS", "%", 10.0, &[(&panel.peer_loss, TX, "PEER"), (&panel.loss, RX, "RX")], live);
    graph(pen, cell(2), "DELAY", "ms", 50.0, &[(&panel.rtt_ms, TEXT, "RTT"), (&panel.jitter_ms, RX, "JIT")], live);
    graph(pen, cell(3), "PLAYOUT BUFFER", "ms", 200.0, &[(&panel.buffer_ms, RX, "")], live);
}

fn log(pen: &Pen, r: Rect, panel: &Panel) {
    pen.frame(r);
    // Left: integrity and playout counters.
    let s = panel.stats.as_ref();
    let counters: [(&str, u64, Rgb); 6] = [
        ("AUTH FAIL", s.map_or(0, |s| s.auth_failures), RED),
        ("REPLAYS", s.map_or(0, |s| s.replays), AMBER),
        ("CONCEALED", s.map_or(0, |s| s.playout.concealed_units), TEXT),
        ("LATE", s.map_or(0, |s| s.playout.late), TEXT),
        ("RESYNC", s.map_or(0, |s| s.playout.resyncs), TEXT),
        ("DRY", s.map_or(0, |s| s.playout.underruns), TEXT),
    ];
    let left = Rect { w: r.w * 0.36, ..r }.inset(8.0);
    for (i, (name, count, alarm)) in counters.into_iter().enumerate() {
        let cell = Rect { y: left.y + (i / 3) as f64 * (left.h / 2.0), h: left.h / 2.0, ..left }.column(i % 3, 3, 6.0);
        pen.text(cell.x + 2.0, cell.y + 11.0, 10.0, false, DIM, name);
        let c = if count > 0 { alarm } else { DIM };
        pen.text(cell.x + 2.0, cell.y + 27.0, 14.0, true, c, &count.to_string());
    }
    // Right: the last steps of this connection, with times.
    let x = r.x + r.w * 0.36 + 8.0;
    let lines = panel.log.len().saturating_sub(4);
    for (i, (at, text)) in panel.log[lines..].iter().enumerate() {
        let y = r.y + 18.0 + i as f64 * 15.0;
        pen.text(x, y, 11.0, false, DIM, &format!("{:7.2}s", at.as_secs_f32()));
        pen.text_fitted(x + 70.0, y, r.x + r.w - 10.0 - (x + 70.0), 11.0, TEXT, text);
    }
}

fn diagnosis(pen: &Pen, r: Rect, panel: &Panel, blink: bool) {
    pen.frame(r);
    let (color, tag) = match panel.diagnosis.severity {
        Severity::Nominal => (GREEN, "OK"),
        Severity::Notice => (RX, "NOTE"),
        Severity::Warning => (AMBER, "WARN"),
        Severity::Fault => (RED, "FAULT"),
    };
    let lamp = Rect { x: r.x + 8.0, y: r.y + 8.0, w: 62.0, h: r.h - 16.0 };
    let lit = panel.diagnosis.severity < Severity::Fault || blink;
    pen.fill_rect(lamp, if lit { color } else { UNLIT });
    pen.text_centered(lamp, 12.0, true, if lit { (0.05, 0.06, 0.07) } else { color }, tag);
    pen.text_fitted(lamp.x + lamp.w + 12.0, r.y + r.h / 2.0 + 5.0, r.w - lamp.w - 32.0, 14.0, TEXT, &panel.diagnosis.text);
}
