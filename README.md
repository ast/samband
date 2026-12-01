# Samband

Encrypted one-to-one voice calls over very narrow links, from about
2 kbit/s. Push-to-talk and full duplex, Codec2 and Opus, Noise-based
end-to-end encryption, and diagnostics that show why a call sounds the way it
does.

The wire protocol is specified in [docs/PROTOCOL.md](docs/PROTOCOL.md) with
test vectors in `docs/test-vectors/`, so other clients can be written.

## Status

Working: the protocol core, six bitrate profiles, direct calls, calls through
a relay, the relay server, and a command-line client with WAV or live audio.

Not yet built: the GTK4 instrument-panel application, pairing (QR, short
code), SAS, TOTP call-in codes, constant-rate mode, automatic bitrate
adaptation, the YubiKey ignition key, multi-relay failover and the direct
path upgrade for relayed calls. The CLI answers calls automatically and keeps
keys in plain files.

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
`--psk` adds a pairing secret, `--drop N` simulates packet loss. Each side
prints one status line per second: wire bitrates, loss, jitter, round-trip
time, playout buffer, concealment, authentication failures, what the peer
reports about our stream, and audio levels. Use a headset: there is no echo
cancellation yet.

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
| `crates/samband-cli` | `samband` command-line client |
| `crates/samband-relay` | `sambandd` |
| `nix/module.nix` | NixOS module for the relay |

## License

MIT, see [LICENSE](LICENSE). Codec2 (LGPL-2.1) is used as a system library
and linked dynamically; Opus is BSD-licensed.
