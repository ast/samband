//! `samband`: command-line client for direct calls, mainly for testing.

mod wav;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use samband_core::audio::{AudioSink, AudioSource};
use samband_core::{
    CallConfig, CallIn, Command, EndReason, Event, Identity, PROFILES, Peer, Profile, Rate, Role, Route,
    Stats,
};
use samband_proto::{DIRECT_PORT, RELAY_PORT, base32, totp};
use samband_proto::handshake::NO_PSK;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(name = "samband", version, about = "Narrowband encrypted voice calls")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a key file and print its public key.
    Keygen { file: PathBuf },
    /// Print the public key of a key file.
    Pubkey { file: PathBuf },
    /// List the bitrate profiles.
    Profiles,
    /// Show the default microphone and speaker.
    Devices,
    /// Run the start-up self-test (crypto known answers, codec round trips).
    Selftest,
    /// Create a call-in secret and print it with its authenticator URI.
    TotpNew,
    /// Print the current call-in code for a secret (base32).
    TotpCode { secret: String },
    /// Call a peer, directly at a known address or through a relay.
    Call {
        /// Address of the peer, host:port, for a direct call.
        #[arg(required_unless_present = "relay")]
        remote: Option<SocketAddr>,
        #[command(flatten)]
        opts: CallOpts,
    },
    /// Wait for the peer to call.
    Listen {
        #[command(flatten)]
        opts: CallOpts,
    },
}

#[derive(Args)]
struct CallOpts {
    /// Our key file (see `keygen`).
    #[arg(long)]
    key: PathBuf,
    /// The peer's public key, hex.
    #[arg(long)]
    peer: String,
    /// Pairing secret shared with the peer, 64 hex digits.
    #[arg(long)]
    psk: Option<String>,
    /// Go through this relay (host:port or host; default port 7919) instead of calling directly.
    #[arg(long, requires = "relay_key", conflicts_with = "remote")]
    relay: Option<String>,
    /// The relay's public key, hex.
    #[arg(long, requires = "relay")]
    relay_key: Option<String>,
    /// Local address to bind. Default: port 7927 when listening, any port when calling.
    #[arg(long)]
    bind: Option<SocketAddr>,
    /// Bitrate profile for what we send (see `profiles`).
    #[arg(long, default_value = "p3")]
    profile: String,
    /// Choose the profile automatically from the peer's loss reports,
    /// never above --profile.
    #[arg(long)]
    auto: bool,
    /// Constant-rate transmission: fixed-size packets at a fixed interval,
    /// also in silence, so an observer cannot see who talks when.
    #[arg(long)]
    tfs: bool,
    /// Calling: the current call-in code from your authenticator.
    #[arg(long)]
    totp_code: Option<u32>,
    /// Listening: require a valid call-in code for this secret (base32).
    #[arg(long)]
    totp_secret: Option<String>,
    /// WAV file to send (16-bit PCM; 8, 16, 24 or 48 kHz). The call ends when it does.
    #[arg(long = "in")]
    input: Option<PathBuf>,
    /// WAV file to record received audio to.
    #[arg(long = "out")]
    output: Option<PathBuf>,
    /// Send the default microphone.
    #[arg(long, conflicts_with = "input")]
    mic: bool,
    /// Play received audio on the default speaker.
    #[arg(long, conflicts_with = "output")]
    speaker: bool,
    /// Hang up after this many seconds.
    #[arg(long)]
    duration: Option<f32>,
    /// Playout buffer start delay in milliseconds.
    #[arg(long, default_value_t = 120)]
    playout_delay: u32,
    /// Testing aid: drop this percentage of outgoing packets.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=100))]
    drop: u8,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Cmd::Keygen { file } => {
            let identity = Identity::generate().map_err(|e| e.to_string())?;
            write_key(&file, &identity)?;
            println!("{}", hex::encode(identity.public()));
            Ok(())
        }
        Cmd::Pubkey { file } => {
            println!("{}", hex::encode(read_key(&file)?.public()));
            Ok(())
        }
        Cmd::Profiles => {
            println!("name  codec          packet  wire rate (IPv4)");
            for p in PROFILES {
                let codec = format!("{:?}", p.codec);
                println!("{:<5} {:<38} {:>4} ms  {:>6.2} kbit/s", p.name, codec, p.packet_ms, p.wire_bitrate() as f32 / 1000.0);
            }
            Ok(())
        }
        Cmd::Devices => {
            let (input, output) = samband_platform::audio::default_devices();
            println!("microphone: {}", input.as_deref().unwrap_or("none"));
            println!("speaker:    {}", output.as_deref().unwrap_or("none"));
            Ok(())
        }
        Cmd::Selftest => {
            let lines = samband_core::selftest();
            for line in &lines {
                println!("{}  {}", if line.passed { "PASS" } else { "FAIL" }, line.name);
            }
            if lines.iter().all(|l| l.passed) { Ok(()) } else { Err("self-test failed".into()) }
        }
        Cmd::TotpNew => {
            // 20 random bytes, the size authenticators expect for SHA-1.
            let random = Identity::generate().map_err(|e| e.to_string())?;
            let secret = &random.secret()[..20];
            println!("secret: {}", base32::encode(secret));
            println!("enrol:  {}", totp::enrolment_uri(secret, "call-in"));
            Ok(())
        }
        Cmd::TotpCode { secret } => {
            let secret = base32::decode(&secret).ok_or("the secret must be base32")?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_secs();
            println!("{:06}", totp::code(&secret, totp::step(now), totp::DIGITS));
            Ok(())
        }
        Cmd::Call { remote, opts } => call(Role::Caller, remote, opts),
        Cmd::Listen { opts } => call(Role::Listener, None, opts),
    }
}

fn write_key(path: &Path, identity: &Identity) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(file, "{}", hex::encode(identity.secret())).map_err(|e| e.to_string())
}

fn read_key(path: &Path) -> Result<Identity, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Identity::from_secret(parse_key(text.trim(), "key file")?))
}

fn parse_key(text: &str, what: &str) -> Result<[u8; 32], String> {
    hex::decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("{what} must be 64 hex digits"))
}

fn resolve_relay(text: &str) -> Result<SocketAddr, String> {
    use std::net::ToSocketAddrs;
    let with_port = if text.parse::<SocketAddr>().is_ok() || text.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        text.to_string()
    } else {
        format!("{text}:{RELAY_PORT}")
    };
    with_port
        .to_socket_addrs()
        .map_err(|e| format!("--relay {text}: {e}"))?
        .next()
        .ok_or_else(|| format!("--relay {text}: no address found"))
}

fn call(role: Role, remote: Option<SocketAddr>, opts: CallOpts) -> Result<(), String> {
    let profile: &'static Profile = Profile::by_name(&opts.profile)
        .ok_or_else(|| format!("unknown profile '{}' (see `samband profiles`)", opts.profile))?;
    let route = match (&opts.relay, &opts.relay_key) {
        (Some(relay), Some(key)) => {
            Route::Relay { addr: resolve_relay(relay)?, key: parse_key(key, "--relay-key")? }
        }
        _ => Route::Direct { remote },
    };
    // Only a direct listener needs a well-known port.
    let direct_listener = role == Role::Listener && matches!(route, Route::Direct { .. });
    let bind = opts.bind.unwrap_or_else(|| {
        SocketAddr::from(([0, 0, 0, 0], if direct_listener { DIRECT_PORT } else { 0 }))
    });
    let cfg = CallConfig {
        identity: read_key(&opts.key)?,
        peers: vec![Peer {
            key: parse_key(&opts.peer, "--peer")?,
            psk: opts.psk.as_deref().map(|p| parse_key(p, "--psk")).transpose()?.unwrap_or(NO_PSK),
        }],
        role,
        route,
        bind,
        rate: if opts.auto { Rate::Auto { cap: profile } } else { Rate::Fixed(profile) },
        tfs: opts.tfs,
        totp_code: opts.totp_code,
        call_in: opts
            .totp_secret
            .as_deref()
            .map(|s| base32::decode(s).filter(|b| !b.is_empty()).ok_or("--totp-secret must be base32"))
            .transpose()?
            .map(CallIn::new),
        playout_delay_ms: opts.playout_delay,
        drop_percent: opts.drop,
        auto_accept: true,
        duplex: true,
        stats_interval: Duration::from_secs(1),
    };

    // Keeps the sound devices open for the duration of the call.
    let (_live, microphone, speaker) = samband_platform::audio::open(opts.mic, opts.speaker)?;
    let source: Option<Box<dyn AudioSource>> = match (&opts.input, microphone) {
        (Some(path), _) => {
            let wav = wav::WavSource::open(path)?;
            eprintln!("sending {} ({:.1} s) with profile {}", path.display(), wav.seconds(), profile.name);
            Some(Box::new(wav))
        }
        (None, Some(mic)) => {
            eprintln!("sending the microphone with profile {}; Ctrl-C hangs up", profile.name);
            Some(Box::new(mic))
        }
        (None, None) => None,
    };
    let sink: Option<Box<dyn AudioSink>> = match (&opts.output, speaker) {
        (Some(path), _) => Some(Box::new(wav::WavSink::create(path)?)),
        (None, Some(speaker)) => Some(Box::new(speaker)),
        (None, None) => None,
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let reason = runtime.block_on(async move {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let (command_tx, command_rx) = mpsc::unbounded_channel();

        tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                print_event(&event);
            }
        });
        let hangup = command_tx.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = hangup.send(Command::Hangup);
            }
        });
        if let Some(seconds) = opts.duration {
            let hangup = command_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs_f32(seconds)).await;
                let _ = hangup.send(Command::Hangup);
            });
        }
        samband_core::run(cfg, source, sink, event_tx, command_rx).await
    });
    match reason.map_err(|e| e.to_string())? {
        EndReason::LocalHangup => eprintln!("call ended: we hung up"),
        EndReason::RemoteHangup => eprintln!("call ended: peer hung up"),
        EndReason::Timeout => return Err("call lost: nothing received from the peer for 15 s".into()),
        EndReason::NoAnswer => return Err("no answer to the handshake".into()),
        EndReason::Unavailable => return Err("the peer is not registered at the relay".into()),
    }
    Ok(())
}

fn print_event(event: &Event) {
    match event {
        Event::Listening(addr) => eprintln!("bound to {addr}"),
        Event::Registered { relay } => eprintln!("registered at relay {relay}"),
        Event::PipeOpen => eprintln!("relay opened a pipe to the peer"),
        Event::HandshakeSent { attempt } => eprintln!("handshake sent (attempt {attempt})"),
        Event::Secure { remote, handshake_hash, .. } => {
            eprintln!("SECURE with {remote}, session {}", hex::encode(&handshake_hash[..8]))
        }
        Event::Incoming => eprintln!("incoming call"),
        Event::Accepted => eprintln!("call accepted"),
        Event::Mode { duplex, tfs } => eprintln!(
            "peer set mode: {}, constant rate {}",
            if *duplex { "duplex" } else { "simplex" },
            if *tfs { "on" } else { "off" }
        ),
        Event::Profile(profile) => eprintln!("rate control: now sending {}", profile.name),
        Event::Refused { reason } => eprintln!("call attempt refused: {reason}"),
        Event::Roamed { remote } => eprintln!("peer moved to {remote}"),
        Event::Stats(stats) => print_stats(stats),
    }
}

fn print_stats(s: &Stats) {
    let kbit = |bps: u32| bps as f32 / 1000.0;
    let level = |db: Option<f32>| db.map_or("  --".to_string(), |d| format!("{d:4.0}"));
    let rtt = s.rtt_ms.map_or("--".to_string(), |r| format!("{r:.0}"));
    let peer = s.remote.map_or("peer: no report yet".to_string(), |r| {
        let loss = if r.expected == 0 {
            0.0
        } else {
            100.0 * f32::from(r.expected.saturating_sub(r.received)) / f32::from(r.expected)
        };
        format!("peer sees loss {loss:.0}% jit {}ms buf {}ms", r.jitter_ms, r.buffer_ms)
    });
    println!(
        "[{:4.0}s] {} tx {:5.2}k rx {:5.2}k | loss {:3.0}% jit {:3.0}ms rtt {rtt}ms buf {}ms conceal {} late {} resync {} dry {} | auth-fail {} replay {} | {peer} | mic {} spk {} dBFS",
        s.elapsed.as_secs_f32(),
        s.profile,
        kbit(s.tx_bps),
        kbit(s.rx_bps),
        s.rx_loss_percent,
        s.jitter_ms,
        s.buffer_ms,
        s.playout.concealed_units,
        s.playout.late,
        s.playout.resyncs,
        s.playout.underruns,
        s.auth_failures,
        s.replays,
        level(s.mic_dbfs),
        level(s.speaker_dbfs),
    );
}
