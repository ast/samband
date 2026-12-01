{
  description = "Samband: narrowband encrypted VoIP";

  inputs.nixpkgs.url = "nixpkgs";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f nixpkgs.legacyPackages.${s});
    in {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          nativeBuildInputs = with pkgs; [
            # Rust
            cargo rustc clippy rustfmt rust-analyzer
            # Native build helpers
            pkg-config cmake clang
            # Link simulation and inspection (tc netem, captures)
            iproute2 tcpdump
            # Audio file tooling for CLI tests
            sox espeak-ng
          ];
          buildInputs = with pkgs; [
            # UI
            gtk4 libadwaita
            # Codecs
            libopus codec2
            # Audio I/O
            alsa-lib pipewire
            # Ignition key (FIDO2 hmac-secret) and device events
            libfido2 udev
          ];
          LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });
    };
}
