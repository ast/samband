# NixOS module for the Samband relay.
self:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.sambandd;
  allowFile = pkgs.writeText "sambandd-allow" (lib.concatLines cfg.allowedKeys);
in
{
  options.services.sambandd = {
    enable = lib.mkEnableOption "the Samband rendezvous and relay server";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.sambandd;
      defaultText = lib.literalExpression "samband.packages.\${system}.sambandd";
      description = "The sambandd package to run.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 7919;
      description = "UDP port to listen on.";
    };

    address = lib.mkOption {
      type = lib.types.str;
      default = "[::]";
      description = "Address to bind; the default accepts IPv4 and IPv6.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the UDP port in the firewall.";
    };

    allowedKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "8f40c5adb68f25624ae5b214ea767a6ec94d829d3d7b5e1ad1ba6f3e2138285f" ];
      description = ''
        Client public keys (hex) the relay serves. Empty means any client may
        register. List every party, callers and callees alike.
      '';
    };

    verbose = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Log registrations and pipes (key prefixes only).";
    };
  };

  config = lib.mkIf cfg.enable {
    networking.firewall.allowedUDPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];

    # The relay key is created on first start in /var/lib/sambandd/relay.key.
    # Its public half is printed in the journal at every start:
    #   journalctl -u sambandd | grep 'public key'
    systemd.services.sambandd = {
      description = "Samband relay";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];
      serviceConfig = {
        ExecStart = lib.escapeShellArgs (
          [ (lib.getExe cfg.package) "run" "--key" "/var/lib/sambandd/relay.key"
            "--bind" "${cfg.address}:${toString cfg.port}" ]
          ++ lib.optionals (cfg.allowedKeys != [ ]) [ "--allow" "${allowFile}" ]
          ++ lib.optional cfg.verbose "--verbose"
        );
        Restart = "always";
        RestartSec = 2;
        DynamicUser = true;
        StateDirectory = "sambandd";
        StateDirectoryMode = "0700";
        # No privileges are needed beyond one UDP socket and the key file.
        CapabilityBoundingSet = "";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" ];
        RestrictNamespaces = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [ "@system-service" "~@privileged" ];
      };
    };
  };
}
