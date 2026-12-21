# NixOS module for the nix-p2p decentralized binary-cache daemon (task-10).
#
# Two responsibilities, kept deliberately small:
#   1. Run the product daemon as a systemd service (real nix-daemon + systemd
#      is the S2 truth layer the container harness cannot reach).
#   2. Wire nix.settings ADDITIVELY so the local daemon is the PREFERRED
#      substituter while an explicit upstream stays as a direct fallback.
#
# The additive wiring is the module-level invariant AC#3 asserts: a node whose
# daemon never starts must still boot and substitute via the fallback. That is
# why the daemon carries an explicit `?priority=10` URL param and the upstream
# `?priority=50` - client-side ordering that is deterministic regardless of the
# priority a cache advertises in its nix-cache-info (ref: bmcgee.ie TIL). The
# one exception is an upstream that IS the NixOS-default cache.nixos.org: the
# default substituter set already names it, so the module must not add a second
# entry (see `upstreamIsDefaultCache`).
#
# It consumes the flake's `packages.<system>.daemon` (= `daemon-libp2p`, crane
# single binary, meta.mainProgram = "daemon-libp2p"); it never rebuilds the daemon. `package` is a
# required option so the module has no opinion on which build it runs.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.nix-p2p;
  # libp2p sub-options (TASK-207). Read here so the ExecStart assembly below stays
  # terse; every field is inert unless `cfg.libp2p.enable`.
  lcfg = cfg.libp2p;

  # TASK-120: the operator PROFILE is the authoritative, validated participation MODE. It maps
  # DOWN onto the shipped libp2p flags (the daemon binary owns the identical fail-fast checks, so
  # this stays a thin mapping surface, not a second policy). The four modes mirror
  # `daemon_core::SharingProfile`:
  #   * upstream-only  -> NO p2p give/consume flags (the fail-safe default; a fresh install)
  #   * consume-only   -> --libp2p-leech (fetch from peers, serve/announce NOTHING)
  #   * lan-share      -> --libp2p-provider over an isolated substrate (no public allowlist)
  #   * public-share   -> --libp2p-provider + --libp2p-announce-after-fetch + the public-NAR
  #                       allowlist door (per-NAR announce gate)
  # The profile is used only when libp2p is enabled; upstream-only needs no libp2p at all.
  profile = lcfg.profile;
  isProvider = lcfg.provider || profile == "lan-share" || profile == "public-share";
  isLeech = lcfg.leech || profile == "consume-only";
  # TASK-241: a ROUTER is a kad-server + relay that carries NO content (serves + announces
  # NOTHING). It is the DHT-infrastructure role the give/consume modes cannot express - a
  # dedicated bootstrap/relay root. Selected via `profile = "router"` (or the low-level `router`).
  isRouter = lcfg.router || profile == "router";
  wantsAnnounceAfterFetch = lcfg.announceAfterFetch || profile == "public-share";
  # TASK-273 (discovery-only, Option B): resolve the tri-state mDNS option against the profile — the
  # SAME rule the daemon's SharingProfile::default_lan_mdns encodes (ON only for lan-share). `null`
  # follows the profile; an explicit true/false wins. Drives both the ExecStart flag and the
  # upstream-only assertion. lan-share defaults DISCOVERY only — SUPPLY (seeds/announceAfterFetch)
  # and a listen stay the operator's explicit choice (a bare lan-share fails loud on missing
  # supply/listen; auto-defaulting those is deferred to TASK-278).
  mdnsEnabled = if lcfg.mdns != null then lcfg.mdns else (profile == "lan-share");
  # TASK-120 AC#3: the FROZEN per-profile budget artifact (the SAME JCS document the daemon embeds,
  # content-hash-verifies and surfaces in --preflight). Read here so the shipped systemd unit can
  # install a REAL OS ceiling for the one budget that OS-enforces cleanly — the open-FD count — from
  # the SAME source of truth, rather than a hand-copied number that could drift from the artifact.
  budgetArtifact = builtins.fromJSON (builtins.readFile ../artifacts/profile-budget-v1.json);
  # The active profile's frozen budget (all five profiles are present; `profile` is enum-constrained).
  activeBudget = budgetArtifact.profiles.${profile};
  # Local daemon URL, pinned ahead of everything with an explicit priority so
  # ordering does not depend on the advertised nix-cache-info Priority.
  daemonSubstituter = "http://127.0.0.1:${toString cfg.port}?priority=10";
  # The upstream doubles as the direct fallback: when the daemon is down, Nix
  # skips it (proxy closes the connection) and substitutes here instead. Without this an
  # additive-invariant boot would have nowhere to fall back to.
  fallbackSubstituter = "${cfg.upstream}?priority=50";
  # EXCEPT when the upstream IS cache.nixos.org (exact HOST match, any scheme or
  # trailing path/query): NixOS's own nix.settings default already provides that
  # cache (priority 40), so adding our ?priority=50 copy would give Nix TWO
  # substituters naming the SAME cache - an extra nix-cache-info fetch plus a
  # duplicate fallback 404 on every miss. There the NixOS default IS the fallback
  # (its advertised priority 40 still orders behind the daemon's explicit 10), so
  # the module adds ONLY the daemon. Every other upstream keeps the explicit
  # fallback above - the daemon-off boot invariant must not lose it.
  upstreamIsDefaultCache =
    builtins.match "https?://cache[.]nixos[.]org([/?#].*)?" cfg.upstream != null;
  upstreamRelayUrl = "http://127.0.0.1:${toString cfg.upstreamRelay.port}";
  daemonUpstream = if cfg.upstreamRelay.enable then upstreamRelayUrl else cfg.upstream;
  # NixOS leaves changed .socket units running across a live switch. Give a
  # new bind address its own socket and matching proxy so that removal stops
  # the old pair even when the proxy has never been activated.
  primaryUnit = "nix-p2p-http-${toString cfg.port}";
  relayUnit = "nix-p2p-relay-http-${toString cfg.upstreamRelay.port}";
  primarySocket = "${primaryUnit}.socket";
  relaySocket = "${relayUnit}.socket";
  # Reserve both addresses independently of the workers. Activating a proxy
  # must never start a stopped worker. A missing backend closes the request.
  httpSocket = port: {
    wantedBy = [ "sockets.target" ];
    # Reserve the listener even if the kernel lacks the additional guard.
    # No ordinary user should be able to bind it during boot.
    wants = [ "nix-p2p-loopback-guard.service" ];
    after = [ "nix-p2p-loopback-guard.service" ];
    listenStreams = [ "127.0.0.1:${toString port}" ];
    socketConfig.NoDelay = true;
    # IP_TRANSPARENT requires network privileges. The bind address remains
    # exactly 127.0.0.1. The input rule below checks this flag on the listener.
    socketConfig.Transparent = true;
  };
  backendPath = name: "/run/${name}/http.sock";
  httpProxy = name: {
    serviceConfig = {
      ExecStart = "${config.systemd.package}/lib/systemd/systemd-socket-proxyd ${backendPath name}";
      DynamicUser = true;
      Group = "${name}-ipc";
      CapabilityBoundingSet = "";
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      RestrictAddressFamilies = [ "AF_UNIX" ];
    };
  };
  listenerPorts = [ cfg.port ] ++ lib.optional cfg.upstreamRelay.enable cfg.upstreamRelay.port;
  # Long-running clients can retain any URL published this boot. Keep a
  # root-owned union in /run, shared across generations and cleared by reboot.
  guardDir = "/run/nix-p2p-loopback";
  # A wildcard with no matches is valid on machines that have never enabled
  # the module and in the NixOS ruleset build check. Staging files never match.
  # NixOS applies the saved deletion script on stop and before the next
  # generation's script on reload. Pair each full flush with the guard in
  # that same transaction, including when switching to a non-flushing host
  # configuration. With per-table deletion the guard is independently owned.
  retainedFirewall = {
    networking.nftables.extraDeletions = lib.mkIf
      (config.networking.nftables.enable && config.networking.nftables.flushRuleset)
      (lib.mkAfter ''
        table ip nix_p2p_loopback {
          include "${guardDir}/*.nft"
        }
      '');
  };
  guardFile = pkgs.writeText "nix-p2p-loopback.nft" ''
    table ip nix_p2p_loopback
    delete table ip nix_p2p_loopback
    table ip nix_p2p_loopback {
      include "${guardDir}/rules.nft"
    }
  '';
  installGuard = toString (pkgs.writeShellScript "nix-p2p-install-guard" ''
    set -euo pipefail
    export PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.util-linux pkgs.nftables ]}
    umask 077
    install -d -m 0700 ${guardDir}
    cd ${guardDir}
    exec 9>lock
    flock 9
    {
      if [ -e ports ]; then cat ports; fi
      printf '%s\n' ${lib.concatMapStringsSep " " toString listenerPorts}
    } | sort -nu > ports.new
    mv ports.new ports
    ports=$(paste -sd, ports)
    cat > rules.new <<EOF
    chain verify_listener {
      socket transparent 1 socket wildcard 0 return
      reject with tcp reset
    }
    chain check_loopback {
      type filter hook input priority -10; policy accept;
      iifname "lo" ip daddr 127.0.0.1 tcp dport { $ports } tcp flags & (syn | ack) == syn jump verify_listener
    }
    EOF
    mv rules.new rules.nft
    nft -f ${guardFile}
  '');
  # Reject an obvious local loop before either service starts. Hostname aliases
  # still require the operator to point upstream at the actual external cache.
  upstreamLoops = lib.any (port:
    let
      # parse_authority accepts bare local authorities. Linux also routes
      # connects to the unspecified IPv4 address back to the local host.
      # getaddrinfo accepts decimal integers and octal/hex IPv4 components.
      # Require dotted notation at a listener port so a single number cannot
      # encode any of 127/8. Preserve ordinary remote IPv4 addresses.
      number = "([0-9]+|0x[0-9a-f]+)";
      loopback = "(127|0+177|0x0*7f)([.]${number}){1,3}";
      unspecified = "(0x?0*)([.]0x?0*){1,3}";
      # The daemon splits on the final colon. Reject ambiguous unbracketed
      # IPv6 on listener ports and recognize bracketed mapped loopback.
      bareV6 = "[0-9a-f.]*:[0-9a-f.:]+";
      mapped = "[[](0*:)+ffff:(127[.][0-9.]+|7f[0-9a-f]{2}:[0-9a-f]+)[]]";
      host = "(localhost[.]?|${number}|${loopback}|${unspecified}|[[]::1[]]|${bareV6}|${mapped})";
      matches = prefix: suffix: builtins.match
        "${prefix}${host}${suffix}([/?.#].*)?" (lib.toLower cfg.upstream) != null;
    in
      matches "(https?://)?" ":[+]?0*${toString port}"
      || (port == 80 && matches "(http://)?" "")
      || (port == 443 && matches "https://" "")
  ) listenerPorts;
in
{
  options.services.nix-p2p = {
    enable = lib.mkEnableOption "the nix-p2p decentralized binary cache daemon";

    package = lib.mkOption {
      type = lib.types.package;
      description = ''
        The daemon package to run: the `daemon-libp2p` binary. Wire the flake's
        `packages.<system>.daemon` (an alias of `packages.<system>.daemon-libp2p`)
        here - the module never rebuilds it.
      '';
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8082;
      description = ''
        Loopback TCP port reserved by a port-specific socket unit
        (nix-p2p-http-8082.socket by default). Leave the socket
        active when stopping the daemon. A dedicated nftables input rule
        protects configured loopback ports from unprivileged listeners.
        Live activation requires nftables socket matching. All daemon and
        relay ports used this boot stay protected after port changes and
        disable, so clients holding old URLs cannot reach other listeners.
        Reboot before reusing a retired port or removing the module import.
        Keeping the import lets NixOS nftables reload the guard even when
        disabled. An external firewall flush can remove this protection.
      '';
    };

    upstream = lib.mkOption {
      type = lib.types.str;
      example = "http://cache.example.org:5000";
      description = ''
        Upstream binary cache the daemon fetches from. It is ALSO wired as an
        explicit direct-fallback substituter (`?priority=50`), so a daemon-off
        boot still substitutes.
      '';
    };

    upstreamRelay = {
      enable = lib.mkEnableOption ''
        an independent loopback upstream-only service for HTTP egress when
        the peer daemon is confined to specific network interfaces
      '';
      port = lib.mkOption {
        type = lib.types.port;
        default = 8083;
        description = ''
          Loopback port reserved by a port-specific socket unit
          (nix-p2p-relay-http-8083.socket by default). Keep this socket
          active when stopping the relay. Must differ from port.
          This process follows normal host routing, has its own DynamicUser,
          no peer transport, no signing credentials and no persistent cache.
          The configured upstream remains Nix's direct fallback.
        '';
      };
    };

    trustedPublicKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "cache.example.org-1:abc..." ];
      description = ''
        Public keys added to nix.settings.trusted-public-keys so the signed
        content the daemon relays is accepted. require-sigs stays on (the NixOS
        default); this module never turns signature checking off. Additive: it
        merges with the system default keys.
      '';
    };

    narinfoCacheDir = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "/var/lib/nix-p2p/narinfo";
      description = ''
        Persistent narinfo disk-cache directory (daemon task-8). ON BY DEFAULT
        (TASK-29): a fresh service persists narinfo across restarts, so a warm
        daemon serves the repeat narinfo locally instead of re-fetching upstream
        (TASK-28 moved the fsync off the async worker, making default-enabling
        safe). The default lives ONE LEVEL BELOW the `StateDirectory`-managed
        `/var/lib/nix-p2p` (which the DynamicUser owns and can write); the daemon
        creates the `narinfo/` subdir. Set to `null` to turn the cache OFF (the
        module then passes `--no-narinfo-cache`). CAUTION: a CUSTOM path (anything
        other than the default) is treated as EXPLICIT, so if the DynamicUser cannot
        write it the daemon fails fast and systemd restart-loops - point it at a
        StateDirectory / `ReadWritePaths` the service owns. Privacy note: which narinfos were
        fetched are now recorded on LOCAL disk - a local, re-derivable, count-capped
        cache, not a network disclosure; TASK-120 will refine the state-dir/mode.
      '';
    };

    # ---- libp2p P2P node options (TASK-207) --------------------------------
    # ADDITIVE: with `libp2p.enable = false` (the default) the service is exactly
    # the wave-1 HTTP substituter above - no `--libp2p-*` flag is appended, so the
    # existing TASK-10 e2e-vm is untouched. Set `libp2p.enable` to deploy the shipped libp2p
    # node - the decentralized directory + NAR transfer + NAT traversal
    # (AutoNAT/DCUtR/relay). Each option maps 1:1 to a `daemon-libp2p` CLI flag;
    # daemon-libp2p owns the cross-flag validation (a provider needs a listen and a
    # seed/store; a consumer needs a bootstrap), so this module stays a thin
    # flag-assembly surface and does not re-encode that policy.
    libp2p = {
      enable = lib.mkEnableOption "the libp2p P2P node (decentralized directory + NAR transfer + NAT traversal)";

      profile = lib.mkOption {
        type = lib.types.enum [ "upstream-only" "consume-only" "lan-share" "public-share" "router" ];
        default = "upstream-only";
        description = ''
          The authoritative, validated operator PARTICIPATION MODE (TASK-120,
          `daemon_core::SharingProfile`). Maps onto the shipped libp2p flags:

          - `upstream-only` (DEFAULT, fail-safe): HTTP upstream fallback only. No P2P
            serving, publication, public-DHT participation or third-party discovery -
            merely enabling the service emits no P2P give/consume traffic.
          - `consume-only`: fetch from peers but serve NOTHING and announce NOTHING
            (appends `--libp2p-leech`). A consumer still discloses what it looks up.
          - `lan-share`: serve + announce to same-scope LAN peers (sets
            `--libp2p-provider`, no public allowlist). Auto-enables LAN mDNS (see the
            `mdns` option): this host multicasts its presence, NodeId, and listen
            multiaddrs to the local link and answers any LAN querier — opt out with
            `libp2p.mdns = false`.
          - `public-share`: serve + announce over a public substrate, gated per NAR by
            the public-NAR allowlist (sets `--libp2p-provider`,
            `--libp2p-announce-after-fetch`, and REQUIRES `publicAllowlistPath` +
            `libp2pTrustedPublicKeys`). Invalid/privacy-contradictory combinations FAIL
            at evaluation (see the assertions below) rather than silently downgrading.
          - `router` (TASK-241): a pure kad-SERVER + circuit-v2 relay for OTHERS, carrying
            NO content (sets `--libp2p-router`; serves NOTHING, announces NOTHING). This is
            the dedicated bootstrap/relay-root role the give/consume modes cannot express:
            `consume-only` is a kad CLIENT (cannot be a bootstrap root) and the provider
            modes require content to serve. Requires `listen`; `relayServer = false` makes
            it a kad-only bootstrap (no reservation service). Combining it with any give-side
            option FAILS at evaluation.

          The lower-level `provider`/`leech`/`announceAfterFetch` booleans still exist for
          fine control; the profile is the recommended surface and its guarantees are the
          ones the assertions enforce.
        '';
      };

      provider = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Run as a PROVIDER (`--libp2p-provider`): serve + announce the configured seeds/store paths. Usually set via `profile` instead.";
      };

      leech = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Consume-only LEECH (`--libp2p-leech`): fetch from peers, serve + announce NOTHING. Usually set via `profile = \"consume-only\"`.";
      };

      router = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "ROUTER (`--libp2p-router`, TASK-241): a kad-SERVER + relay for others, carrying NO content (serves + announces NOTHING). Requires `listen`. Usually set via `profile = \"router\"`.";
      };

      customBuilds = {
        relaySigned = lib.mkEnableOption "relaying existing outputs signed by trusted LAN builders without a signing key";
        enable = lib.mkEnableOption "sharing locally built outputs using an explicit LAN signing key";
        signingKeyFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Runtime absolute path to a Nix secret signing key. Loaded as a systemd credential; never put secret key contents in the Nix store. Required when customBuilds.enable is true.";
        };
        trustedPublicKeys = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          description = ''
            Explicit LAN signing authorities (Nix name:base64 public keys).
            Enables peer metadata consumption; independent of enabling local signing.
            These keys also enter Nix trusted-public-keys and authorize arbitrary
            store paths, not a path prefix. Discovery and publication are LAN confined.
            Never copied into the public-NAR publication allowlist.
          '';
        };
      };

      announceAfterFetch = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Announce-after-fetch (`--libp2p-announce-after-fetch`): on LAN, share verified upstream-signed paths already in the store or added later, within the announce budget. Requires `provider`. Usually set via `profile = \"public-share\"`.";
      };

      lanHoldingsEncoding = lib.mkOption {
        type = lib.types.nullOr (lib.types.enum [ "exact" "bloom" ]);
        default = null;
        description = "lan-share holdings exchange encoding (`--lan-holdings-encoding`, docs/lan-holdings.md). `null` keeps the daemon default (exact).";
      };

      lanMinPeerBandwidth = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.unsigned;
        default = null;
        description = "Bytes per second below which a lan-share custom path is not fetched from a LAN peer (`--lan-min-peer-bandwidth`, docs/lan-holdings.md); Nix then builds it. `null` keeps the daemon default (no minimum).";
      };

      narRedirect = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "lan-share: answer a NAR the daemon sends upstream with a 302 to the upstream file, so Nix downloads it itself (the daemon listens on loopback, so Nix reaches what the daemon reaches). `false` passes `--no-nar-redirect`: the daemon proxies those NARs.";
      };

      announceBudget = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Distinct store paths this node announces/serves from its store (`--libp2p-announce-budget`; lan-share caps it at 150000 with LRU eviction). `null` keeps the daemon default (256).";
      };

      relayServer = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Run the circuit-v2 relay SERVER (accept reservations + forward circuits).
          Default `true` (the permissionless-swarm intent: any public node helps
          NAT'd peers). Set `false` (appends `--libp2p-no-relay-server`) for a
          kad-only node - a dedicated bootstrap that offers NO reservation service,
          so it can never be an ALTERNATIVE relay path. relay-client/autonat/dcutr
          stay intact; only the server behaviour is dropped.
        '';
      };

      listen = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "/ip4/192.168.2.3/tcp/4001" "/ip4/10.0.0.5/tcp/4001/p2p/12D3.../p2p-circuit" ];
        description = ''
          `--libp2p-listen` multiaddrs (repeatable). A NAT'd provider lists TWO: a
          direct transport bind AND a relay `/…/p2p-circuit` reservation address.
        '';
      };

      externalAddresses = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "/ip4/10.0.0.5/tcp/4001" ];
        description = ''
          `--libp2p-external-address` self-advertised reachable multiaddrs
          (repeatable). A RELAY node sets its public address here so its circuit-v2
          reservation vouchers cite it (else clients abort NoAddressesInReservation).
        '';
      };

      bootstrap = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "12D3KooWBr7c...@/ip4/10.0.0.5/tcp/4001" ];
        description = "`--libp2p-bootstrap <PeerId>@<multiaddr>` kad entry peers (repeatable).";
      };

      scope = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "`--libp2p-scope`: the kad/identify network scope, isolating this network from others.";
      };

      mdns = lib.mkOption {
        type = lib.types.nullOr lib.types.bool;
        default = null;
        description = ''
          `--libp2p-mdns` (TASK-257): LAN mDNS peer-ADDRESS discovery. TRI-STATE
          (TASK-273): `null` (DEFAULT) follows the profile — ON for
          `profile = "lan-share"`, OFF for every other profile; `true` forces it
          on; `false` is an explicit opt-out that reaches the daemon as
          `--libp2p-no-mdns` (so a lan-share operator can decline LAN discovery and
          get the fail-loud undiscoverable-provider guard instead of a silent
          default-on). SCOPE (TASK-273 is discovery-only): lan-share auto-enables
          LAN mDNS DISCOVERY only — the node must still be given a supply
          (`seedNar` / `provideStore` / `announceAfterFetch`) AND a `listen` to
          actually SERVE; a bare `profile = "lan-share"` with neither FAILS LOUD at
          startup (it does not silently pretend to serve). Full zero-config supply
          + reachability defaults are deferred to TASK-278.
          When enabled, a same-scope neighbour on the LAN is discovered over
          link-local multicast with NO `bootstrap` entry - the zero-config answer
          for a private org pool. Discovered addresses feed the SAME kad bootstrap
          path an explicit `bootstrap` uses; mDNS supplies peer ADDRESSES only and
          is NEVER a second content-discovery mechanism (content discovery stays
          kad-exclusive). It is axis-1 LOCAL discovery only - it does NOT imply
          serving, announcing, or public participation - and it DISCLOSES this
          host's presence + NodeId to every device on the LAN (surfaced by
          `--preflight`/`--status`). REFUSED under `profile = "upstream-only"`
          (which runs no P2P). As an entry path it satisfies a consumer's
          bootstrap requirement, so a consume-only node needs neither a `bootstrap`
          nor a public entry peer when `mdns` is on.
        '';
      };

      mainlineRendezvous = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          `--libp2p-mainline-rendezvous` (TASK-258 SPIKE): use the BitTorrent
          Mainline DHT as a peer-ADDRESS RENDEZVOUS - announce membership under one
          well-known infohash and `get_peers` it to learn member addresses that feed
          the SAME kad bootstrap path. DEFAULT OFF. Unlike LAN mDNS this is
          PUBLIC-network participation, so it is REFUSED fail-closed under
          `profile = "upstream-only"` AND `profile = "lan-share"` (both must emit
          ZERO packets to public DHT/Mainline infrastructure per the Wave-2c privacy
          contract). It requires at least one `mainlineBootstrap` entry - there is NO
          default (we never contact router.bittorrent.com). SPIKE STATUS: it is an
          EXPERIMENTAL decision-prototype, not a shipped default; it supplies
          ADDRESSES only and is NEVER a content-discovery mechanism. The measured
          node-MEMBERSHIP enumeration cost is recorded in the TASK-258 report; this
          does NOT enumerate content HOLDINGS.
        '';
      };

      mainlineBootstrap = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          `--libp2p-mainline-bootstrap <host:port>` (TASK-258): the LOCAL Mainline
          DHT entry point(s) the rendezvous bootstraps against. There is deliberately
          NO default (no public router), so `mainlineRendezvous = true` with an empty
          list fails closed at startup.
        '';
      };

      identitySeed = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          DEPRECATED (still honored for back-compat, but WARNS at evaluation): the node's
          identity seed as a LITERAL string (64 hex chars = 32 bytes). A literal seed lands
          verbatim in the unit's ExecStart, so it is world-readable BOTH in the Nix store
          AND via /proc/<pid>/cmdline - treat every seed ever configured this way as
          disclosed and ROTATE it. Prefer `identitySeedFile`, which loads the seed from a
          runtime file through a systemd credential.
        '';
      };

      identitySeedFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          Runtime path to the node's identity seed file (64 hex chars = 32 bytes; trailing
          whitespace is ignored). Wired as a systemd LoadCredential
          (`libp2p-identity-seed`) and passed to the daemon as
          `--libp2p-identity-seed-file`, so the seed never lands in the world-readable Nix
          store nor on argv. Pins the node's PeerId so peers can address it offline (a
          relay/bootstrap node needs a fixed identity). Inert unless `libp2p.enable`; when
          both this and the deprecated literal `identitySeed` are set the config is refused
          (they pin the SAME identity). When NEITHER is set the daemon keeps its
          state-dir-persisted generated identity.
        '';
      };

      stateDir = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "`--libp2p-state-dir`: per-node durable identity + anti-rollback state directory.";
      };

      provideStore = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "sha256:0pgs...=/nix/store/xxxx-foo" ];
        description = "`--libp2p-provide-store <narhash>=<storepath>`: serve a real store path via `nix-store --dump` on demand (repeatable).";
      };

      seedNar = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "`--libp2p-seed-nar <narhash>=<path/to/raw.nar>`: serve an in-memory raw NAR (repeatable).";
      };

      printPeerAddress = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "`--libp2p-print-peer-address`: log the provider's PeerId + listen addresses (LIBP2P-PROVIDER-ADDR).";
      };

      publicAllowlistPath = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          `--libp2p-public-allowlist-path`: the on-disk public-NAR allowlist that
          gates a PROVIDER's public (bootstrapped) announce. NOTE: with the default
          DynamicUser sandbox, `StateDirectory=nix-p2p` makes /var/lib/nix-p2p a
          SYMLINK, and the daemon's O_NOFOLLOW parent-dir check refuses a symlinked
          parent - so point this at a path ONE LEVEL BELOW the state root, e.g.
          `/var/lib/nix-p2p/state/allowlist` (the daemon creates the `state/` dir).
        '';
      };

      libp2pTrustedPublicKeys = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "`--libp2p-trusted-public-key`: trusted narinfo-signing keys that prove a NAR public for the announce allowlist (repeatable).";
      };

      provePublicNarinfo = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "l30jg5xg...=/path/to/foo.narinfo" ];
        description = "`--libp2p-prove-public-narinfo <store-hash>=<narinfo>`: prove each seed public at startup, populating the allowlist (repeatable).";
      };
    };
  };

  config = lib.mkMerge [ retainedFirewall (lib.mkIf cfg.enable {
    # TASK-120 AC#2: invalid or privacy-contradictory profile combinations FAIL at EVALUATION,
    # precisely - never a silent downgrade into a weaker-than-asked mode. These mirror the daemon
    # binary's fail-fast checks (`daemon_core::SharingProfile::derive`), catching the misconfig at
    # `nixos-rebuild` time instead of a systemd restart-loop.
    assertions = [
      {
        assertion = lcfg.customBuilds.trustedPublicKeys == [ ] ||
          builtins.match "http://cache[.]nixos[.]org[.]?([:/?#].*)?" (lib.toLower cfg.upstream) == null;
        message = "LAN metadata authorization requires HTTPS for cache.nixos.org, including through the relay.";
      }
      {
        assertion = !cfg.upstreamRelay.enable || cfg.upstreamRelay.port != cfg.port;
        message = "services.nix-p2p.upstreamRelay.port must differ from services.nix-p2p.port.";
      }
      {
        assertion = !upstreamLoops;
        message = "services.nix-p2p.upstream must point to a cache outside the active nix-p2p listeners.";
      }
      {
        assertion = !lcfg.customBuilds.relaySigned ||
          (!lcfg.customBuilds.enable && lcfg.customBuilds.trustedPublicKeys != [ ] && lcfg.announceAfterFetch);
        message = "Keyless LAN relay requires trustedPublicKeys and announceAfterFetch with customBuilds.enable disabled.";
      }
      {
        assertion = !lcfg.customBuilds.enable || (lcfg.enable && profile == "lan-share"
          && lcfg.customBuilds.signingKeyFile != null && lcfg.customBuilds.trustedPublicKeys != [ ]
          && lcfg.stateDir != null);
        message = "LAN custom-build sharing requires libp2p.enable, lan-share, stateDir, a runtime signingKeyFile and trustedPublicKeys.";
      }
      {
        assertion = lcfg.customBuilds.trustedPublicKeys == [ ] || (lcfg.enable && profile == "lan-share"
          && lcfg.publicAllowlistPath == null && lcfg.scope == null);
        message = "LAN custom-build trust requires confined lan-share with default scope and no public allowlist.";
      }

      {
        # A consume-only leech gives nothing back: it cannot also be a provider / announce / allowlist.
        assertion = !(isLeech && (isProvider || wantsAnnounceAfterFetch || lcfg.publicAllowlistPath != null));
        message = "services.nix-p2p.libp2p: consume-only/leech serves NOTHING and announces NOTHING; it cannot be combined with a provider profile, announceAfterFetch, or a public allowlist. Choose one participation mode.";
      }
      {
        # public-share REQUIRES the per-NAR allowlist door - otherwise it is not the gated public mode.
        assertion = profile != "public-share" || lcfg.publicAllowlistPath != null;
        message = "services.nix-p2p.libp2p.profile = \"public-share\" requires libp2p.publicAllowlistPath (the per-NAR announce gate). Set it, or use \"lan-share\" for an isolated substrate.";
      }
      {
        # A public allowlist with no trusted key can prove NOTHING public - every announce would refuse.
        assertion = lcfg.publicAllowlistPath == null || lcfg.libp2pTrustedPublicKeys != [ ];
        message = "services.nix-p2p.libp2p.publicAllowlistPath requires at least one entry in libp2p.libp2pTrustedPublicKeys; without a trusted narinfo-signing key nothing can be proven public and every announce would be refused.";
      }
      {
        # announce-after-fetch needs the serve axis (a provider) to advertise what it fetched.
        assertion = !wantsAnnounceAfterFetch || isProvider;
        message = "services.nix-p2p.libp2p.announceAfterFetch requires a provider profile (lan-share/public-share) or libp2p.provider = true.";
      }
      {
        # A give/consume profile is inert unless the libp2p node is enabled - refuse the silent no-op.
        assertion = profile == "upstream-only" || lcfg.enable;
        message = "services.nix-p2p.libp2p.profile = \"${profile}\" requires libp2p.enable = true (and a package that speaks the libp2p flags). upstream-only is the only profile that needs no libp2p node.";
      }
      {
        # TASK-241: a router carries NO content - it cannot also be a provider/leech/announce/allowlist
        # (a router that serves would be a give-side backdoor). Mirrors the daemon's RouterServes.
        assertion = !isRouter || !(isProvider || isLeech || wantsAnnounceAfterFetch || lcfg.publicAllowlistPath != null);
        message = "services.nix-p2p.libp2p: a router (profile = \"router\" / libp2p.router) is a kad-server + relay that carries NO content; it cannot be combined with a provider profile, leech, announceAfterFetch, or a public allowlist. Choose one participation mode.";
      }
      {
        # TASK-241: a router must BIND a transport (it is a bootstrap/relay root others dial).
        assertion = !isRouter || lcfg.listen != [ ];
        message = "services.nix-p2p.libp2p: a router (profile = \"router\") requires libp2p.listen (it binds a kad-server + relay that others dial as a bootstrap/relay root).";
      }
      {
        # TASK-257: upstream-only stays zero-P2P and emits ZERO multicast; it cannot enable mDNS.
        # Mirrors the daemon's refusal of --libp2p-mdns under upstream-only (axis-1 discovery must
        # not sneak a swarm/multicast onto a pure-HTTP node). Select consume-only for a LAN consumer.
        assertion = !mdnsEnabled || profile != "upstream-only";
        message = "services.nix-p2p.libp2p.mdns = true requires a P2P profile (consume-only/lan-share/public-share/router); upstream-only runs no P2P and must emit zero mDNS multicast.";
      }
      {
        # TASK-258 SPIKE: the Mainline rendezvous is PUBLIC-network participation, REFUSED under
        # upstream-only AND lan-share (both emit ZERO packets to public DHT/Mainline infra per the
        # Wave-2c contract). Mirrors the daemon's parse_config refusal.
        assertion = !lcfg.mainlineRendezvous || (profile != "upstream-only" && profile != "lan-share");
        message = "services.nix-p2p.libp2p.mainlineRendezvous = true is public-network participation and is refused under profile = \"upstream-only\" and profile = \"lan-share\" (both must emit ZERO packets to public DHT/Mainline infrastructure). Select consume-only/public-share/router.";
      }
      {
        # TASK-258: no default public router — an enabled rendezvous needs a local Mainline entry.
        assertion = !lcfg.mainlineRendezvous || lcfg.mainlineBootstrap != [ ];
        message = "services.nix-p2p.libp2p.mainlineRendezvous = true requires at least one libp2p.mainlineBootstrap host:port (there is no default; we never contact router.bittorrent.com).";
      }
      {
        # The identity seed's two sources pin the SAME node identity (the daemon fails closed
        # on the equivalent flag pair), so both set is ambiguous - refuse at evaluation.
        assertion = !(lcfg.enable && lcfg.identitySeed != null && lcfg.identitySeedFile != null);
        message = "services.nix-p2p.libp2p: set either identitySeed (deprecated literal) or identitySeedFile, not both - they pin the same node identity.";
      }
    ];

    # A literal identitySeed keeps working (back-compat) but is DEPRECATED: it is embedded
    # verbatim in the nix-p2p-daemon ExecStart, i.e. world-readable in the Nix store and via
    # /proc/<pid>/cmdline. Warn (never silently break a config) and tell the operator to
    # migrate to identitySeedFile AND rotate the seed - anything ever configured literally
    # must be considered disclosed.
    warnings = lib.optional (lcfg.enable && lcfg.identitySeed != null)
      "services.nix-p2p.libp2p.identitySeed is deprecated: the seed is embedded literally in the nix-p2p-daemon ExecStart (world-readable Nix store + /proc/<pid>/cmdline). Migrate to libp2p.identitySeedFile and ROTATE the existing seed.";

    users.groups.nix-p2p-daemon-ipc = { };
    users.groups.nix-p2p-upstream-ipc = lib.mkIf cfg.upstreamRelay.enable { };
    # On a live switch protect the new URLs before /etc/nix/nix.conf exposes
    # them, even if a process already owns a port and the socket unit fails.
    system.activationScripts.nixP2pGuard = lib.stringAfter [ "specialfs" ] ''
      if [ -e /run/current-system ]; then
        ${installGuard} || exit 1
      fi
    '';
    system.activationScripts.etc.deps = [ "nixP2pGuard" ];
    systemd.services.nix-p2p-loopback-guard = {
      description = "Protect Nix cache URLs from unprivileged listeners";
      wantedBy = [ "sysinit.target" ];
      before = [ "sysinit.target" "shutdown.target" ];
      after = [ "systemd-modules-load.service" "local-fs.target" ];
      conflicts = [ "shutdown.target" ];
      unitConfig.DefaultDependencies = false;
      reloadIfChanged = true;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = installGuard;
        ExecReload = installGuard;
      };
    };
    systemd.sockets.${primaryUnit} = httpSocket cfg.port;
    systemd.services.${primaryUnit} = httpProxy "nix-p2p-daemon";
    systemd.sockets.${relayUnit} = lib.mkIf cfg.upstreamRelay.enable (httpSocket cfg.upstreamRelay.port);
    systemd.services.${relayUnit} = lib.mkIf cfg.upstreamRelay.enable (httpProxy "nix-p2p-upstream");

    systemd.services.nix-p2p-daemon = {
      description = "nix-p2p decentralized binary cache daemon";
      wantedBy = [ "multi-user.target" ];
      requires = [ primarySocket ] ++ lib.optional cfg.upstreamRelay.enable relaySocket;
      after = [ "network.target" primarySocket ] ++ lib.optionals cfg.upstreamRelay.enable [ relaySocket "nix-p2p-upstream.service" ];
      environment.NIX_CACHE_HTTP_SOCKET = backendPath "nix-p2p-daemon";
      wants = lib.optional cfg.upstreamRelay.enable "nix-p2p-upstream.service";
      # A libp2p PROVIDER serving real store paths (`--libp2p-provide-store`)
      # regenerates each NAR on demand via `nix-store --dump`, so nix must be on
      # the service PATH. Only when libp2p is enabled; the wave-1 HTTP service
      # spawns nothing.
      path = lib.optionals lcfg.enable [ config.nix.package ];
      serviceConfig = {
        LoadCredential = lib.optionals (lcfg.customBuilds.enable && lcfg.customBuilds.signingKeyFile != null)
          [ "lan-signing-key:${lcfg.customBuilds.signingKeyFile}" ]
          # The identity seed rides the same credential channel as the signing key: the unit
          # text carries only the credential NAME and the runtime FILE PATH, never the bytes.
          ++ lib.optionals (lcfg.enable && lcfg.identitySeedFile != null)
            [ "libp2p-identity-seed:${lcfg.identitySeedFile}" ];
        ExecStart = lib.escapeShellArgs (
          [
            (lib.getExe cfg.package)
            "--listen"
            "127.0.0.1:${toString cfg.port}"
            "--upstream"
            daemonUpstream
          ]
          # TASK-29: the narinfo cache is default-on. A concrete dir passes
          # `--narinfo-cache-dir`; `null` is an explicit opt-out that passes
          # `--no-narinfo-cache` (never relying on the daemon's built-in default,
          # since $HOME under DynamicUser is not a dependable write target).
          ++ (
            if cfg.narinfoCacheDir != null then
              [ "--narinfo-cache-dir" cfg.narinfoCacheDir ]
            else
              [ "--no-narinfo-cache" ]
          )
          # libp2p P2P node flags (TASK-207). Empty unless `libp2p.enable`, so the
          # wave-1 HTTP-only service is byte-identical when libp2p is off. Each list
          # option expands to its repeatable flag; the scalars append when set.
          ++ lib.optionals lcfg.enable (
            # TASK-120: emit the AUTHORITATIVE --profile so the binary's compat-shim cross-check
            # (derive_from_flags MUST equal --profile) validates the module's own profile->flag
            # mapping end-to-end - a module mapping bug becomes a fail-fast startup error, not a
            # silent mislabel. Kept inside the libp2p block so the wave-1 HTTP-only ExecStart is
            # byte-identical when libp2p is off (the daemon defaults to upstream-only anyway).
            [ "--profile" profile ]
            # The profile-derived give/consume flags. `isProvider`/`isLeech`/`wantsAnnounceAfterFetch`
            # fold the profile together with the low-level booleans.
            ++ lib.optionals isProvider [ "--libp2p-provider" ]
            ++ lib.optionals isLeech [ "--libp2p-leech" ]
            ++ lib.optionals isRouter [ "--libp2p-router" ]
            ++ lib.optionals wantsAnnounceAfterFetch [ "--libp2p-announce-after-fetch" ]
            ++ lib.optionals (lcfg.announceBudget != null) [ "--libp2p-announce-budget" (toString lcfg.announceBudget) ]
            ++ lib.optionals (lcfg.lanHoldingsEncoding != null) [ "--lan-holdings-encoding" lcfg.lanHoldingsEncoding ]
            ++ lib.optionals (lcfg.lanMinPeerBandwidth != null) [ "--lan-min-peer-bandwidth" (toString lcfg.lanMinPeerBandwidth) ]
            ++ lib.optionals (!lcfg.narRedirect) [ "--no-nar-redirect" ]
            ++ lib.optionals lcfg.customBuilds.relaySigned [ "--lan-relay-signed" ]
            ++ lib.optionals lcfg.customBuilds.enable [ "--lan-share-custom-builds" "--lan-signing-key-file" "%d/lan-signing-key" ]
            ++ lib.concatMap (k: [ "--lan-trusted-public-key" k ]) lcfg.customBuilds.trustedPublicKeys
            ++ lib.optionals (!lcfg.relayServer) [ "--libp2p-no-relay-server" ]
            ++ lib.concatMap (a: [ "--libp2p-listen" a ]) lcfg.listen
            ++ lib.concatMap (a: [ "--libp2p-external-address" a ]) lcfg.externalAddresses
            ++ lib.concatMap (b: [ "--libp2p-bootstrap" b ]) lcfg.bootstrap
            ++ lib.optionals (lcfg.scope != null) [ "--libp2p-scope" lcfg.scope ]
            # TASK-257/273: tri-state LAN mDNS. `--libp2p-mdns` when resolved ON; the explicit
            # `--libp2p-no-mdns` opt-out MUST reach the daemon when the operator set mdns = false
            # (so it hits the fail-loud undiscoverable-provider guard, never a silent default-on).
            # Under a null non-lan-share profile neither is emitted (mDNS stays off by default).
            ++ lib.optionals mdnsEnabled [ "--libp2p-mdns" ]
            ++ lib.optionals (lcfg.mdns == false) [ "--libp2p-no-mdns" ]
            # TASK-258 SPIKE: Mainline DHT peer-address rendezvous (default OFF).
            ++ lib.optionals lcfg.mainlineRendezvous [ "--libp2p-mainline-rendezvous" ]
            ++ lib.concatMap (s: [ "--libp2p-mainline-bootstrap" s ]) lcfg.mainlineBootstrap
            # The identity seed's TWO sources (exactly ONE allowed - the assertions above
            # refuse both): the deprecated literal argv form (back-compat; warns), and the
            # credential-file form (%d is systemd's credential directory). The daemon resolves
            # them identically; only the file form keeps the seed off argv and out of the store.
            ++ lib.optionals (lcfg.identitySeed != null) [ "--libp2p-identity-seed" lcfg.identitySeed ]
            ++ lib.optionals (lcfg.identitySeedFile != null) [ "--libp2p-identity-seed-file" "%d/libp2p-identity-seed" ]
            ++ lib.optionals (lcfg.stateDir != null) [ "--libp2p-state-dir" lcfg.stateDir ]
            ++ lib.concatMap (s: [ "--libp2p-provide-store" s ]) lcfg.provideStore
            ++ lib.concatMap (s: [ "--libp2p-seed-nar" s ]) lcfg.seedNar
            ++ lib.optionals lcfg.printPeerAddress [ "--libp2p-print-peer-address" ]
            ++ lib.optionals (lcfg.publicAllowlistPath != null) [ "--libp2p-public-allowlist-path" lcfg.publicAllowlistPath ]
            ++ lib.concatMap (k: [ "--libp2p-trusted-public-key" k ]) lcfg.libp2pTrustedPublicKeys
            ++ lib.concatMap (n: [ "--libp2p-prove-public-narinfo" n ]) lcfg.provePublicNarinfo
          )
        );
        # TASK-120 AC#3: bound the daemon's open file descriptors with a REAL OS ceiling sourced from
        # the active profile's FROZEN open_fds_count. `LimitNOFILE` caps the process's HARD
        # RLIMIT_NOFILE (systemd's default hard cap is ~512K; this lowers it to the profile budget),
        # a bound the kernel enforces — the shipped mechanism codex's AC#3 crux requires, not a
        # suggestion. Visibility: `--preflight` is a SEPARATE process, so it shows the profile-declared
        # value + whether the rlimit is in force FOR THAT INVOCATION — NOT the running service's live
        # limit. The running service's in-force RLIMIT_NOFILE/MemoryMax are visible via
        # `systemctl show nix-p2p-daemon -p LimitNOFILE -p MemoryMax` (this module does not enable the
        # daemon's opt-in `--status-listen` admin surface). Applied
        # only when the libp2p node is enabled: the wave-1 HTTP-only service keeps its byte-identical
        # ExecStart AND its default rlimits (its fd pressure is trivial).
        LimitNOFILE = lib.mkIf lcfg.enable activeBudget.open_fds_count;
        # TASK-120 AC#3: a COARSE total-RSS BACKSTOP on the cgroup, so total process memory is bounded
        # by a REAL kernel mechanism (not nothing). This is DELIBERATELY NOT `transient_ram_bytes_ram`:
        # that field is a transient WORKING-SET planning figure (256 MiB) that is LESS than the enforced
        # 1 GiB in-flight serve ceiling, so MemoryMax=transient_ram would OOM-kill the daemon before it
        # could use the inflight budget the daemon itself grants (a scope mismatch — working-set vs
        # total RSS). Instead the backstop is 2x the enforced in-flight NAR envelope
        # (`inflight_nar_bytes_uncompressed_nar`, 1 GiB), so it sits WELL ABOVE the daemon's own
        # admission envelope (not expected to fire in normal operation) — a runaway/leak that grows past
        # 2 GiB is killed and restarted (Restart=on-failure + the S2 fallback keep builds working)
        # rather than wedging the host. The load-bearing per-NAR/inflight memory is separately bounded by
        # ServeBudget; the daemon surfaces the effective cgroup memory.max in --preflight.
        # UNCONDITIONAL: the backstop applies with libp2p off too. `profile` then defaults to
        # upstream-only, so the figure is the SAME one the sibling nix-p2p-upstream unit
        # enforces - and the HTTP-only daemon serves through the same in-flight NAR envelope,
        # so the same runaway/leak class needs the same kernel bound.
        MemoryMax = toString (2 * activeBudget.inflight_nar_bytes_uncompressed_nar);
        # A crashing daemon must never wedge the box: on-failure restart, and
        # the substituter wiring below keeps builds working via the fallback
        # while it is down (the S2 additive invariant).
        Restart = "on-failure";
        RestartSec = 1;
        Group = "nix-p2p-daemon-ipc";
        RuntimeDirectory = "nix-p2p-daemon";
        RuntimeDirectoryMode = "0750";
        DynamicUser = true;
        # A private, non-world-writable /var/lib/nix-p2p owned 0700 by the
        # DynamicUser: home for the default narinfo disk cache (TASK-29, on by
        # default) AND, when libp2p is enabled, the node's durable state + the
        # public-NAR allowlist (whose anti-tamper check refuses a world-writable
        # parent). Always present now - the wave-1 HTTP service needs it for the
        # default narinfo cache dir - UNLESS the operator has turned the cache off
        # (narinfoCacheDir = null) and libp2p is disabled, in which case no state
        # dir is required at all.
        StateDirectory = lib.mkIf (cfg.narinfoCacheDir != null || lcfg.enable) "nix-p2p";
        StateDirectoryMode = "0700";
        # SANDBOX, parity with the sibling nix-p2p-upstream unit below: this daemon holds
        # the LAN signing key credential and parses untrusted LAN/upstream input, so it gets
        # the same confinement the upstream relay has, plus what its own duties need.
        # Invariants the daemon's operation imposes on the sandbox:
        #   * sockets: exactly AF_UNIX (the local nix tooling it spawns), AF_INET/AF_INET6
        #     (loopback HTTP listener, upstream fetches, libp2p transports incl. mDNS
        #     multicast) and AF_NETLINK — a PASSIVE query/event family: glibc getifaddrs
        #     (behind libp2p-mdns interface enumeration) and if-watch (wildcard TCP listens)
        #     need rtnetlink; refusing it would silently break LAN mDNS. Anything else is
        #     refused.
        #   * writes: with ProtectSystem="strict" the filesystem hierarchy is read-only; the
        #     writable paths include the HTTP RuntimeDirectory and StateDirectory (systemd makes
        #     them writable automatically), so the default narinfo cache, the libp2p state
        #     dir and the public-NAR allowlist all live under /var/lib/nix-p2p. Credentials
        #     (signing key, identity seed) are READ from %d, never written.
        #   * devices: only systemd's minimal PrivateDevices set (null/zero/full/random/urandom
        #     - the daemon reads /dev/urandom for its generated identity); no real device.
        #   * privilege: the daemon needs NO capability and gains none — an empty
        #     CapabilityBoundingSet plus NoNewPrivileges pin it to the DynamicUser's
        #     unprivileged identity, which is all a spawned nix-store can inherit.
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        CapabilityBoundingSet = "";
        RestrictAddressFamilies = [ "AF_UNIX" "AF_INET" "AF_INET6" "AF_NETLINK" ];
      };
    };

    # Interface confinement is process-wide. Keep the peer process confined
    # while this HTTP-only process can follow VPN/default-route changes.
    # Wants+After, deliberately not Requires: its outage must not stop peers.
    systemd.services.nix-p2p-upstream = lib.mkIf cfg.upstreamRelay.enable {
      description = "nix-p2p upstream HTTP forwarding";
      requires = [ relaySocket ];
      after = [ "network.target" relaySocket ];
      environment.NIX_CACHE_HTTP_SOCKET = backendPath "nix-p2p-upstream";
      serviceConfig = {
        Group = "nix-p2p-upstream-ipc";
        RuntimeDirectory = "nix-p2p-upstream";
        RuntimeDirectoryMode = "0750";
        ExecStart = lib.escapeShellArgs [
          (lib.getExe cfg.package)
          "--listen" "127.0.0.1:${toString cfg.upstreamRelay.port}"
          "--upstream" cfg.upstream
          "--profile" "upstream-only"
          "--no-narinfo-cache"
        ];
        DynamicUser = true;
        Restart = "on-failure";
        RestartSec = 1;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        NoNewPrivileges = true;
        RestrictAddressFamilies = [ "AF_UNIX" "AF_INET" "AF_INET6" ];
        LimitNOFILE = budgetArtifact.profiles.upstream-only.open_fds_count;
        MemoryMax = toString (2 * budgetArtifact.profiles.upstream-only.inflight_nar_bytes_uncompressed_nar);
      };
    };

    # ADDITIVE substituter wiring. These merge with the system default
    # (cache.nixos.org, priority 40); the explicit ?priority params make the
    # final ordering deterministic: daemon (10) first, fallback (50) last.
    # When the upstream IS the default cache, `upstreamIsDefaultCache` drops the
    # fallback entry (the NixOS default already names that cache exactly once),
    # so the daemon (10) stays first and the default (40) remains the fallback.
    nix.settings.substituters =
      [ daemonSubstituter ]
      ++ lib.optionals (!upstreamIsDefaultCache) [ fallbackSubstituter ];
    # Nix 2.31 otherwise aborts on a preferred cache's narinfo 5xx before
    # trying the healthy second cache. This also permits source builds after
    # substitution failures; operators may explicitly set fallback = false.
    # Signature and content verification remain enabled on every cache path.
    nix.settings.fallback = lib.mkDefault true;

    nix.settings.trusted-public-keys = cfg.trustedPublicKeys ++ lcfg.customBuilds.trustedPublicKeys;
  }) ];
}
