# Samband

Encrypted one-to-one voice calls over very narrow links, from about
2 kbit/s. Push-to-talk and full duplex, Codec2 and Opus, Noise-based
end-to-end encryption, and diagnostics that show why a call sounds the way it
does.

The wire protocol is specified in [docs/PROTOCOL.md](docs/PROTOCOL.md) with
test vectors in `docs/test-vectors/`, so other clients can be written.

## Status

Working: the protocol core, six bitrate profiles, direct calls, calls through
a relay, the relay server, a command-line client with WAV or live audio, and
the GTK4 instrument panel with push-to-talk and duplex.

Also working: several contacts with pairing by exchanging one string (shown
as text and QR code), pairings that expire, automatic bitrate adaptation,
constant-rate transmission (an observer cannot see who talks when), TOTP
call-in codes, a start-up self-test, and zeroize.

Not yet built: pairing by short code, SAS, the YubiKey ignition key,
multi-relay failover and the direct path upgrade for relayed calls. Keys are
kept in plain (private) files.

## Build

`direnv allow` (or `nix develop`) provides the toolchain and libraries.

```sh
cargo build --release      # target/release is on PATH inside the dev shell
cargo test --workspace
scripts/loopback-test.sh   # one call per profile over loopback
scripts/relay-test.sh      # a call through a local relay
```

## Try it

Each side needs a key and the other side's public key:

```sh
samband keygen me.key      # prints the public key
samband profiles           # the bitrate ladder
```

Direct call, when one side is reachable (default port 7927):

```sh
# home
samband listen --key home.key --peer <field public key> --mic --speaker
# field
samband call home.example.org:7927 --key field.key --peer <home public key> \
    --profile p0 --mic --speaker
```

Through a relay, when neither side is reachable:

```sh
samband listen --key home.key --peer <field key> --relay relay.example.org \
    --relay-key <relay public key> --mic --speaker
samband call --key field.key --peer <home key> --relay relay.example.org \
    --relay-key <relay public key> --mic --speaker
```

`--in file.wav` and `--out file.wav` replace microphone and speaker,
`--psk` adds a pairing secret, `--auto` picks the profile automatically (with
`--profile` as the ceiling), `--tfs` turns on constant-rate transmission and
`--drop N` simulates packet loss.

Call-in codes: `samband totp-new` prints a secret and an `otpauth://` URI to
enrol in an authenticator app or token. The home side listens with
`--totp-secret <secret>`; the caller adds `--totp-code <current code>`. Each
code is good for one call, and a missing or wrong code gets no answer at all.
`samband selftest` runs the built-in test. Each side
prints one status line per second: wire bitrates, loss, jitter, round-trip
time, playout buffer, concealment, authentication failures, what the peer
reports about our stream, and audio levels. Use a headset: there is no echo
cancellation yet.

## Instrument panel

```sh
samband-gtk            # stand by for calls
samband-gtk --call     # call the configured contact at once
```

**Contacts.** Pair… shows this station's pairing string as text and QR code
and takes in the other station's. One side presses New Pairing String and
gives the string to the other; the other adds it and gives its own string
back. The string contains the shared secret, so exchange it in person or over
a channel you trust. A pairing expires after 90 days by default and the
contact then has to be paired again.

**Setup** holds the station's name, where others can reach it directly, the
port it listens on, a relay to register with, an optional call-in secret, the
pairing lifetime, and Zeroize, which destroys the key, the settings and all
contacts. A station with a relay is reachable both through the relay and
directly. Call uses the selected contact's direct address when it has one and
its relay otherwise.

The panel shows the link state and the authenticated contact, microphone and
speaker levels, wire bitrates, loss in both directions, round trip, jitter
and playout buffer with 60 s of history, a strip of the most recent incoming
packets (received, lost, reordered, rejected), integrity counters, a
timestamped log of the connection, and one line saying what is wrong, if
anything. It uses native GTK widgets and the system theme, light or dark; only
the graphs and the packet strip are drawn by the app. With Duplex off, hold
Hold to Talk or the space bar to transmit.

The microphone and speaker are opened only while a call is up. The key is in
`~/.local/share/samband/identity.key` and settings and contacts in
`~/.config/samband/station.toml`; `SAMBAND_HOME` moves both into one
directory, which lets two stations run on one machine (give the second a
different listen port).

`cargo run -p samband-gtk --example render -- drawn.png lossy` draws the graphs
and the packet strip to an image with synthetic data.

## Relay

`sambandd` is a single small binary with no state beyond its key file.

```sh
sambandd run --key relay.key            # UDP port 7919; prints the public key
sambandd run --key relay.key --allow clients.txt --verbose
```

On NixOS:

```nix
{
  inputs.samband.url = "path:/path/to/samband";   # or a git URL
  # ...
  imports = [ samband.nixosModules.sambandd ];
  services.sambandd = {
    enable = true;
    openFirewall = true;
    # allowedKeys = [ "<client public key>" ... ];
  };
}
```

The flake also has a complete minimal relay system. A Proxmox container
template is built with:

```sh
nix build .#nixosConfigurations.relay.config.system.build.images.proxmox-lxc
```

`nix build .#sambandd-static` gives a static binary for any Linux of the same
CPU architecture. The relay sees which keys register and who calls whom, never
keys or audio.

## Layout

| Path | Contents |
|------|----------|
| `docs/PROTOCOL.md` | The protocol |
| `crates/samband-proto` | Protocol implementation without I/O |
| `crates/samband-media` | Codecs, profiles, packetiser, playout buffer |
| `crates/samband-core` | Call engine, platform-neutral |
| `crates/samband-platform` | Desktop audio (cpal) |
| `crates/samband-panel` | Panel view model and diagnosis rules, no toolkit |
| `crates/samband-store` | Identity, station settings and contacts on disk |
| `crates/samband-cli` | `samband` command-line client |
| `apps/linux-gtk` | `samband-gtk` instrument panel |
| `crates/samband-relay` | `sambandd` |
| `nix/module.nix` | NixOS module for the relay |

## License

MIT, see [LICENSE](LICENSE). Codec2 (LGPL-2.1) is used as a system library
and linked dynamically; Opus is BSD-licensed.
