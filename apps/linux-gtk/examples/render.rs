//! Renders the drawn instruments (packet strip and graphs) to a PNG with
//! synthetic data, on dark and light backgrounds, to check them without a
//! display:
//!
//!   cargo run -p samband-gtk --example render -- out.png [scene]
//!
//! Scenes: call (default), lossy, standby, calling.

use std::time::Duration;

use samband_core::{Event, PacketMark, PlayoutStats, Report, Role, Route, Stats};
use samband_panel::Panel;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "panel.png".into());
    let scene = args.next().unwrap_or_else(|| "call".into());

    let interval = Duration::from_millis(200);
    let mut panel = Panel::new(interval);
    let relay = Route::Relay { addr: "203.0.113.7:7919".parse().unwrap(), key: [7; 32] };
    let peer: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(0x8f));

    match scene.as_str() {
        "standby" => {
            panel.begin(Role::Listener, relay, peer, true);
            panel.apply(&Event::Registered { relay: "203.0.113.7:7919".parse().unwrap() });
        }
        "calling" => {
            panel.begin(Role::Caller, Route::Direct { remote: Some("198.51.100.20:7927".parse().unwrap()) }, peer, false);
            for attempt in 1..=3 {
                panel.apply(&Event::HandshakeSent { attempt });
            }
        }
        _ => {
            let lossy = scene == "lossy";
            panel.begin(Role::Caller, relay, peer, true);
            panel.apply(&Event::Registered { relay: "203.0.113.7:7919".parse().unwrap() });
            panel.apply(&Event::PipeOpen);
            panel.apply(&Event::HandshakeSent { attempt: 1 });
            panel.apply(&Event::Secure { remote: "203.0.113.7:7919".parse().unwrap(), handshake_hash: [0x5b; 32] });
            panel.apply(&Event::Accepted);
            let mut seed = 12345u32;
            let mut random = move || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32
            };
            for tick in 0..300u32 {
                let t = tick as f32 * 0.2;
                // Profile p0: one 88-byte packet every 400 ms in each direction.
                let packet_now = tick % 2 == 0;
                let dropped = lossy && tick > 150 && random() < 0.3;
                let marks = match (packet_now, dropped) {
                    (false, _) => vec![],
                    (true, true) => vec![PacketMark::Lost],
                    (true, false) => vec![PacketMark::Received],
                };
                let stats = Stats {
                    elapsed: Duration::from_secs_f32(t),
                    profile: "p0",
                    tx_bps: if packet_now { 3520 } else { 0 },
                    rx_bps: if packet_now && !dropped { 3520 } else { 0 },
                    tx_packets: u64::from(tick / 2),
                    rx_packets: u64::from(tick / 2),
                    rx_loss_percent: 0.0,
                    jitter_ms: 8.0 + 6.0 * random(),
                    rtt_ms: Some(1380.0 + 120.0 * random()),
                    buffer_ms: 380 + (120.0 * random()) as u32,
                    playout: PlayoutStats {
                        concealed_units: if lossy { u64::from(tick.saturating_sub(150)) * 3 } else { 0 },
                        ..Default::default()
                    },
                    auth_failures: 0,
                    replays: 0,
                    remote: Some(Report {
                        expected: 5,
                        received: if lossy && tick > 200 { 4 } else { 5 },
                        jitter_ms: 9,
                        buffer_ms: 400,
                    }),
                    mic_dbfs: Some(-30.0 + 22.0 * (t * 2.1).sin().abs()),
                    speaker_dbfs: Some(-34.0 + 20.0 * (t * 1.3).cos().abs()),
                    duplex: false,
                    tfs: false,
                    auto_rate: false,
                    transmitting: true,
                    receiving: !lossy,
                    rx_marks: marks,
                };
                panel.apply(&Event::Stats(stats));
            }
        }
    }

    // The strip and the graphs, once on a dark and once on a light
    // background, as they would sit inside the window.
    let (width, height, margin) = (1000, 560, 16.0);
    let surface = cairo::ImageSurface::create(cairo::Format::Rgb24, width, height).expect("surface");
    let cr = cairo::Context::new(&surface).expect("context");
    let inner = f64::from(width) - 2.0 * margin;
    for (row, (background, text)) in
        [((0.14, 0.14, 0.14), (1.0, 1.0, 1.0)), ((0.98, 0.98, 0.98), (0.12, 0.12, 0.12))].into_iter().enumerate()
    {
        let top = row as f64 * f64::from(height) / 2.0;
        cr.set_source_rgb(background.0, background.1, background.2);
        cr.rectangle(0.0, top, f64::from(width), f64::from(height) / 2.0);
        cr.fill().expect("fill");
        let theme = samband_gtk::draw::Theme { text };
        cr.save().expect("save");
        cr.translate(margin, top + margin);
        samband_gtk::draw::strip(&cr, inner, 44.0, &panel, theme);
        cr.translate(0.0, 44.0 + margin);
        samband_gtk::draw::graphs(&cr, inner, 170.0, &panel, theme);
        cr.restore().expect("restore");
    }
    drop(cr);
    let mut file = std::fs::File::create(&path).expect("create output file");
    surface.write_to_png(&mut file).expect("write png");
    println!("wrote {path}");
}
