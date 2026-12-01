# Samband

Encrypted one-to-one voice calls over very narrow links, from about
2 kbit/s. Push-to-talk and full duplex, Codec2 and Opus, Noise-based
end-to-end encryption, and diagnostics that show why a call sounds the way it
does. Written in Rust, with a GTK4 application for Linux, a command-line
client and a small relay server.

*Samband* is Swedish for a connection or a link.

> **Experimental.** The protocol is a draft and nothing here has had an
> independent security review. Do not rely on it where a failure would put
> someone at risk.

## What it does

- **Narrow links.** Six bitrate profiles from 1.76 to 34.6 kbit/s on the
  wire, all overhead included. The lowest carries Codec2 at 700 bit/s and fits
  a 2.4 kbit/s satellite link. The profile can follow the link automatically.
- **Simplex and duplex.** Push-to-talk or an ordinary two-way call,
  switchable during the call.
- **Standard cryptography.** Noise IK with a pre-shared pairing secret
  (X25519, ChaCha20-Poly1305, BLAKE2s), forward secrecy, and identities hidden
  from passive observers.
- **Diagnostics.** Levels, bitrates, loss in both directions, delay, playout
  buffer, a per-packet strip, integrity counters, a connection log, and one
  line that says what is wrong.
- **Reachability.** Direct calls when a station has an address, a small
  self-hosted relay when neither side does. The relay never has keys or audio.
- **Extras from secure-voice hardware.** Constant-rate transmission so an
  observer cannot see who talks when, TOTP call-in codes, pairings that
  expire, a start-up self-test, and zeroize.
- **A written protocol.** [docs/PROTOCOL.md](docs/PROTOCOL.md) with test
  vectors in `docs/test-vectors/`, so other clients can be written.

Not built yet: pairing by short code, a spoken short authentication string,
a hardware-token "ignition key", multi-relay failover, the direct-path
upgrade for relayed calls, and echo cancellation (use a headset). Keys are
kept in private files, not in a hardware or system key store.

## Build

The repository is a Nix flake. `direnv allow` (or `nix develop`) provides the
toolchain and libraries: Rust, GTK4, Opus, Codec2 and ALSA.

```sh
cargo build --release      # target/release is on PATH inside the dev shell
cargo test --workspace
scripts/loopback-test.sh   # one call per profile over loopback
scripts/relay-test.sh      # a call through a local relay
```

Packages: `nix build .#samband-gtk`, `.#samband` (command line) and
`.#sambandd` (relay).

## The application

```sh
samband-gtk            # stand by for calls
samband-gtk --call     # call the first contact at once
```

**Pairing.** Pair… shows this station's pairing string as text and QR code
and takes in the other station's. One side presses New Pairing String and
gives the string to the other; the other adds it and gives its own string
back. The string contains the shared secret, so exchange it in person or over
a channel you trust. A pairing expires after 90 days by default, and the
contact then has to be paired again.

**Setup** holds the station's name, where others can reach it directly, the
port it listens on, a relay to register with, an optional call-in secret, the
pairing lifetime, and Zeroize, which destroys the key, the settings and all
contacts. A station with a relay is reachable both through the relay and
directly. Call uses the selected contact's direct address when it has one and
its relay otherwise.

**During a call** the window shows the link state and the authenticated
contact, microphone and speaker levels, bitrates, loss in both directions,
round trip, jitter and playout buffer with 60 s of history, the most recent
incoming packets (received, lost, reordered, rejected), integrity counters, a
timestamped log, and a diagnosis line. With Duplex off, hold Hold to Talk or
the space bar to transmit. Auto lets the profile follow the link, with the
selected profile as the ceiling. Constant Rate hides talk patterns at the
cost of bandwidth.

The microphone and speaker are opened only while a call is up. The key is in
`~/.local/share/samband/identity.key`, settings and contacts in
`~/.config/samband/station.toml`. `SAMBAND_HOME` moves both into one
directory, which lets two stations run on one machine (give the second a
different listen port).

## The command line

Each side needs a key and the other side's public key:

```sh
samband keygen me.key      # prints the public key
samband profiles           # the bitrate ladder
samband selftest           # crypto known answers and codec round trips
```

A direct call, when one side is reachable (default port 7927):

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

Options:

| Option | Effect |
|--------|--------|
| `--in f.wav`, `--out f.wav` | Use files in place of microphone and speaker |
| `--psk <hex>` | Pairing secret shared by both sides |
| `--profile p0`…`p5` | Bitrate profile for what this side sends |
| `--auto` | Follow the link, with `--profile` as the ceiling |
| `--tfs` | Constant-rate transmission |
| `--totp-secret`, `--totp-code` | Require, or present, a call-in code |
| `--drop N` | Drop N percent of outgoing packets, for testing |

Each side prints one status line per second: bitrates, loss, jitter, round
trip, playout buffer, concealment, authentication failures, what the peer
reports about our stream, and audio levels.

**Call-in codes.** `samband totp-new` prints a secret and an `otpauth://` URI
to enrol in an authenticator app or token. The home side listens with
`--totp-secret <secret>` and the caller adds `--totp-code <current code>`.
Each code is good for one call, and a missing or wrong code gets no answer at
all.

## The relay

`sambandd` is one small binary with no state beyond its key file. It listens
on UDP port 7919.

```sh
sambandd run --key relay.key                               # prints the public key
sambandd run --key relay.key --allow clients.txt --verbose
```

It sees which keys register and who calls whom, never keys or audio.

On NixOS:

```nix
{
  inputs.samband.url = "github:ast/samband";
  # ...
  imports = [ samband.nixosModules.sambandd ];
  services.sambandd = {
    enable = true;
    openFirewall = true;
    # allowedKeys = [ "<client public key>" ... ];
  };
}
```

The flake also has a complete minimal relay system, for example as a Proxmox
container template:

```sh
nix build .#nixosConfigurations.relay.config.system.build.images.proxmox-lxc
```

`nix build .#sambandd-static` gives a static binary for any Linux of the same
CPU architecture.

## Layout

| Path | Contents |
|------|----------|
| `docs/PROTOCOL.md` | The protocol |
| `crates/samband-proto` | Protocol implementation without I/O |
| `crates/samband-media` | Codecs, profiles, packetiser, playout buffer, rate control |
| `crates/samband-core` | Call engine, platform-neutral |
| `crates/samband-store` | Identity, station settings and contacts on disk |
| `crates/samband-panel` | Panel view model and diagnosis rules, no toolkit |
| `crates/samband-platform` | Desktop audio (cpal) |
| `crates/samband-cli` | `samband` command-line client |
| `crates/samband-relay` | `sambandd` |
| `apps/linux-gtk` | `samband-gtk` |
| `nix/module.nix` | NixOS module for the relay |

Everything except `apps/` and `samband-platform` is free of toolkit and
operating-system APIs, so other front ends can reuse it.

## License

MIT, see [LICENSE](LICENSE). Codec2 (LGPL-2.1) is used as a system library
and linked dynamically; Opus is BSD-licensed.
