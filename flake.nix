{
  description = "Samband: narrowband encrypted VoIP";

  inputs.nixpkgs.url = "nixpkgs";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f nixpkgs.legacyPackages.${s});
      # Everything the relay needs: no codecs, audio or UI libraries.
      relay = pkgs: platform: platform.buildRustPackage {
        pname = "sambandd";
        version = "0.1.0";
        src = self;
        cargoLock.lockFile = ./Cargo.lock;
        cargoBuildFlags = [ "-p" "samband-relay" ];
        cargoTestFlags = [ "-p" "samband-relay" "-p" "samband-proto" ];
        meta = {
          description = "Samband rendezvous and relay server";
          license = pkgs.lib.licenses.mit;
          mainProgram = "sambandd";
        };
      };
    in {
      packages = forAll (pkgs: rec {
        sambandd = relay pkgs pkgs.rustPlatform;
        # Fully static (musl) binary that runs on any Linux of the same CPU.
        sambandd-static = relay pkgs pkgs.pkgsStatic.rustPlatform;
        # Command-line client.
        samband = pkgs.rustPlatform.buildRustPackage {
          pname = "samband";
          version = "0.1.0";
          src = self;
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "samband-cli" ];
          cargoTestFlags = [ "-p" "samband-proto" "-p" "samband-media" ];
          nativeBuildInputs = with pkgs; [ pkg-config cmake ];
          buildInputs = with pkgs; [ libopus codec2 alsa-lib ];
          meta = {
            description = "Samband command-line client";
            license = pkgs.lib.licenses.mit;
            mainProgram = "samband";
          };
        };
        # The instrument panel.
        samband-gtk = pkgs.rustPlatform.buildRustPackage {
          pname = "samband-gtk";
          version = "0.1.0";
          src = self;
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "samband-gtk" ];
          cargoTestFlags = [ "-p" "samband-panel" ];
          nativeBuildInputs = with pkgs; [ pkg-config cmake wrapGAppsHook4 ];
          buildInputs = with pkgs; [ gtk4 libopus codec2 alsa-lib ];
          meta = {
            description = "Samband instrument panel (GTK4)";
            license = pkgs.lib.licenses.mit;
            mainProgram = "samband-gtk";
          };
        };
        default = sambandd;
      });

      # services.sambandd for a NixOS host, VM or container.
      nixosModules.sambandd = import ./nix/module.nix self;
      nixosModules.default = self.nixosModules.sambandd;

      # A complete minimal relay system, e.g. for a Proxmox container:
      #   nix build .#nixosConfigurations.relay.config.system.build.images.proxmox-lxc
      nixosConfigurations.relay = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          self.nixosModules.sambandd
          ({ ... }: {
            services.sambandd = { enable = true; openFirewall = true; };
            networking.hostName = "samband-relay";
            system.stateVersion = "26.05";
          })
        ];
      };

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
