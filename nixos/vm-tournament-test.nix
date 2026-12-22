# The VM tournament (TASK-340): how long does `nix-store --realise` of a REAL nixpkgs
# closure take through the deployed nix-p2p setup, against Nix fetching straight from
# a cache.nixos.org-shaped upstream? Reports only; gates nothing.
#
# TOPOLOGY (driver numbering is alphabetical: consumer=1, peer=2, upstream=3)
#   vlan 1 "LAN"  consumer, peer           netem delay lanRttMs/2 on each side
#   vlan 2 "WAN"  consumer, peer, upstream netem delay rttMs + rate on upstream egress
#   upstream  nginx serving the locked closure VERBATIM: cache.nixos.org's own narinfos
#             (cache.nixos.org-1 signatures) and the real .nar.zst bodies, fetched at
#             build time as fixed-output derivations (nixos/vm-tournament/closure.json).
#   consumer  real multi-user nix-daemon; services.nix-p2p lan-share with custom builds,
#             substituters = nix-p2p ?priority=10 + upstream ?priority=50, as deployed.
#   peer      services.nix-p2p lan-share with custom builds (same LAN key); its Nix
#             fetches straight from the upstream when it is given closure paths.
#
# ARMS, in this order (the peer's store only grows, so no provider record outlives
# its content):
#   direct  `--option substituters <upstream>`: Nix -> upstream only.
#   none    nix-p2p chain; the peer is up but holds none of the closure.
#   half    the peer holds the first half (by count) of the closure in dependency order.
#   full    the peer holds the whole closure.
#   frozen  full, but the peer daemon is SIGSTOPped right before each realise (after
#           the consumer proved it can reach it); SIGCONT after.
# Each arm: `runs` COLD realisations (fresh client store, Nix narinfo cache and nix-p2p
# narinfo disk cache moved aside, nix-p2p restarted), then `runs` WARM ones (fresh
# client store only). The client store is "fresh" in the sense that every closure path
# that is not part of the consumer's own system closure is deleted and verified
# invalid; system-closure paths stay valid, as on any real machine.
#
# Every number is integer milliseconds taken inside the consumer VM (`date +%s%N`
# around the realise). Results: $out/results.json and $out/results.txt.
#
# The upstream shaping comes from nixos/vm-tournament/cdn-link.json, measured from the
# build host (`just vm-tournament-measure`); it is recorded in the result.
#
# RUNTIME: about 20 min for the default (3 runs, 46 ms / 9.3 MB/s upstream, 14-core host
# under load), dominated by 30 closure realisations of ~20-40 s each. Nix caches the
# output, so a re-run needs a changed input or `nix store delete` of the last result.
#
# `closureFile` picks the closure (closure.json = mpv; closure-<attr>.json from
# `just vm-tournament-lock --attr <attr>`); `minFetched` is the floor on how many of
# its paths the consumer must actually fetch for the result to mean anything.
# `holdingsEncoding` (exact|bloom, null = daemon default) picks the TASK-335 LAN holdings
# encoding on both nodes; null passes no flag, so an older daemon runs unchanged.
#
# `arms` restricts the arm list; `probeLinks` adds a link probe after the arms
# (iperf3 LAN and upstream, 1 and 8 streams; the daemon's peer NAR path for the largest
# NAR alone and the 8 largest in parallel), recorded under "link_probe".
# `pairedCold` runs a direct cold realise beside each cold realise of every other arm
# (before it in even rounds, after it in odd ones) and reports the median of the per-round ratios ("paired_cold_pct"): host load that
# drifts during a run then hits both sides of each pair, not one arm.
# `loadNote` records the host load the runner applies (e.g. a stress-ng command line);
# it also makes the loaded variant a distinct derivation, so Nix does not reuse an
# unloaded result.
{ pkgs, daemonLibp2p, lanRttMs ? 1, runs ? 3
, closureFile ? ./vm-tournament/closure.json, minFetched ? 100, holdingsEncoding ? null
, arms ? [ "direct" "none" "half" "full" "frozen" ], probeLinks ? false
, loadNote ? null, pairedCold ? false, parity ? null, recordPeerBytes ? false
, checkRestartLookups ? false, releaseControl ? false }:

let
  lib = pkgs.lib;
  module = ./nix-p2p.nix;
  keyless = parity == "keyless";

  lock = lib.importJSON closureFile;
  cdn = lib.importJSON ./vm-tournament/cdn-link.json;
  rttMs = cdn.rtt_ms;
  bandwidthBytesPerS = cdn.bandwidth_bytes_per_s;

  # The lock is only meaningful for the nixpkgs it was taken from.
  lockedRoot =
    let current = builtins.unsafeDiscardStringContext pkgs.${lock.attr}.outPath; in
    if lock.root == current then lock.root
    else throw "vm-tournament: closure.json locks ${lock.root}, but nixpkgs#${lock.attr} is now ${current}; run `just vm-tournament-lock --attr ${lock.attr}`";

  # `default` = null: the field is required. cache.nixos.org omits an empty References.
  narinfoFieldOr = default: key: text:
    let lines = lib.filter (lib.hasPrefix "${key}: ") (lib.splitString "\n" text); in
    if builtins.length lines == 1 then lib.removePrefix "${key}: " (builtins.head lines)
    else if lines == [ ] && default != null then default
    else throw "vm-tournament: narinfo has ${toString (builtins.length lines)} '${key}' lines";
  narinfoField = narinfoFieldOr null;

  storeHashOf = p: builtins.substring 0 32 (lib.removePrefix "/nix/store/" p);

  entries = lib.mapAttrsToList (path: text: rec {
    inherit path text;
    url = narinfoField "URL" text;
    fileHash = narinfoField "FileHash" text;
    fileSize = lib.toInt (narinfoField "FileSize" text);
    narSize = lib.toInt (narinfoField "NarSize" text);
    references = lib.filter (r: r != "" && r != baseNameOf path)
      (lib.splitString " " (narinfoFieldOr "" "References" text));
  }) lock.narinfos;

  # The upstream's document root: narinfos as served by cache.nixos.org, NAR bodies
  # as fixed-output fetches of the exact URL the narinfo names. builtins.fetchurl, not
  # pkgs.fetchurl: a compressed NAR still contains store path literals, which a
  # fixed-output derivation is not allowed to reference.
  upstreamCache = pkgs.linkFarm "vm-tournament-upstream-cache" (
    [{
      name = "nix-cache-info";
      path = pkgs.writeText "nix-cache-info" "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 40\n";
    }]
    ++ map (e: { name = "${storeHashOf e.path}.narinfo"; path = pkgs.writeText "narinfo" e.text; }) entries
    ++ map (e: {
      name = e.url;
      path = builtins.fetchurl {
        url = "https://cache.nixos.org/${e.url}";
        sha256 = lib.removePrefix "sha256:" e.fileHash;
        name = baseNameOf e.url;
      };
    }) entries
  );

  # One LAN signing key for every lan-share node, as in the podman lab. Test-only: the
  # secret lives in the store; a real deployment keeps it out (docs/lan-custom-builds.md).
  lanKey = pkgs.runCommand "vm-tournament-lan-key" { nativeBuildInputs = [ pkgs.nix ]; } ''
    mkdir -p "$out"
    export HOME="$TMPDIR" NIX_STATE_DIR="$TMPDIR/nix-state" NIX_CONF_DIR="$TMPDIR/nix-conf"
    mkdir -p "$NIX_STATE_DIR" "$NIX_CONF_DIR"
    nix-store --generate-binary-cache-key vm-tournament-lan-1 "$out/secret" "$out/public"
  '';
  lanPublicKey = lib.removeSuffix "\n" (builtins.readFile "${lanKey}/public");

  ipLan = n: "192.168.1.${toString n}";
  ipWan = n: "192.168.2.${toString n}";
  upstreamUrl = "http://${ipWan 3}";

  # Measure real Nix invocations inside the disposable supplier. Retain the
  # resolved binary so the probe cannot change which Nix package is executed.
  nixProbe = pkgs.writeShellScriptBin "nix" ''
    if [[ " $* " == *" path-info "* ]]; then
      printf '%s\n' "$@" >> /var/lib/nix-p2p/restart-lookups
    fi
    exec "$VM_REAL_NIX" "$@"
  '';
  lanShareNode = n: { ... }: {
    imports = [ module ];
    virtualisation.vlans = [ 1 2 ];
    virtualisation.memorySize = 2048;
    virtualisation.cores = 4;
    # Room for the system closure plus the largest locked closure (texliveSmall: 594 MiB NAR).
    virtualisation.diskSize = 6144;
    virtualisation.writableStore = true;
    virtualisation.writableStoreUseTmpfs = false;
    networking.firewall.enable = false;
    environment.systemPackages = [ pkgs.iproute2 ] ++ lib.optional probeLinks pkgs.iperf3;
    # Test-only: the cold reset restarts the daemon more often than the default limit.
    systemd.services.nix-p2p-daemon.unitConfig.StartLimitIntervalSec = 0;
    # Measurement-only: the module sets no RUST_LOG, and without it the daemon's tracing
    # lines (serve completions, LAN publication, NARINFO-RACE) never reach the journal.
    # narinfo_race=debug: which source won each narinfo race (NARINFO-RACE);
    # request_timing=debug: per-phase timings of every request (upstream connect/reuse);
    # serve_decline=debug: which serve bound declined a peer's NAR request.
    systemd.services.nix-p2p-daemon.environment.RUST_LOG = "info,narinfo_race=debug,request_timing=debug,serve_decline=debug,fabric_libp2p::metadata=debug"
      + lib.optionalString (parity != null) ",fabric_libp2p::holdings=debug"
      + lib.optionalString (recordPeerBytes && n == 2) ",fabric_libp2p::nar=debug";
    services.nix-p2p = {
      enable = true;
      # Path-specific readiness diagnostics stay inside the disposable supplier.
      package = if parity != null && n == 2 then pkgs.writeShellScriptBin "daemon-libp2p" ''
        ${lib.optionalString checkRestartLookups ''
          export VM_REAL_NIX="$(command -v nix)"
          export PATH="${nixProbe}/bin:$PATH"
          : > /var/lib/nix-p2p/restart-lookups
        ''}
        exec ${lib.getExe daemonLibp2p} --diagnostics "$@"
      '' else daemonLibp2p;
      upstream = upstreamUrl;
      libp2p = {
        enable = true;
        profile = "lan-share";
        # Above the default 256 paths, so the large closure (texliveSmall) fits.
        announceBudget = if parity == null then 4096 else null;
        announceAfterFetch = parity != null;
        lanHoldingsEncoding = holdingsEncoding;
        stateDir = "/var/lib/nix-p2p/state";
        listen = [ "/ip4/${ipLan n}/tcp/4001" ];
        customBuilds = lib.optionalAttrs (!keyless) {
          enable = true;
          signingKeyFile = "${lanKey}/secret";
          trustedPublicKeys = [ lanPublicKey ];
        };
      };
    };
  };

  # Keep the closure and expected hashes out of the test driver's environment.
  # The mpv manifest plus script exceeds Linux's single-argument size limit.
  closureManifest = pkgs.writeText "tournament-closure.json" (builtins.toJSON {
    root = lockedRoot;
    paths = map (e: {
      inherit (e) path references;
      file_size = e.fileSize;
      nar_size = e.narSize;
      nar_hash = if probeLinks then builtins.convertHash {
        hash = lib.removePrefix "sha256:" (narinfoField "NarHash" e.text);
        hashAlgo = "sha256";
        toHashFormat = "base16";
      } else null;
    }) entries;
  });
  paramsPy = builtins.toJSON {
    closure_attr = lock.attr;
    closure_root = lockedRoot;
    closure_locked_at_utc = lock.locked_at_utc;
    cdn_link = cdn;
    upstream_rtt_ms = rttMs;
    upstream_bandwidth_bytes_per_s = bandwidthBytesPerS;
    lan_rtt_ms = lanRttMs;
    runs = runs;
    min_fetched = minFetched;
    inherit arms parity recordPeerBytes checkRestartLookups releaseControl;
    probe_links = probeLinks && parity == null;
    paired_cold = pairedCold;
    holdings_encoding = holdingsEncoding;
    load_note = loadNote;
  };
in
assert runs >= 1 && minFetched >= 1 && rttMs >= 0 && bandwidthBytesPerS > 0 && lanRttMs >= 0;
pkgs.testers.runNixOSTest {
  name = "nix-p2p-vm-tournament-${lock.attr}-lan${toString lanRttMs}ms";

  nodes = {
    consumer = { ... }: {
      imports = [ (lanShareNode 1) ];
      # As deployed (the module's own wiring), minus the unreachable cache.nixos.org.
      nix.settings.substituters = lib.mkForce [
        "http://127.0.0.1:8082?priority=10"
        "${upstreamUrl}?priority=50"
      ];
    };

    peer = { ... }: {
      imports = [ (lanShareNode 2) ];
      # The peer acquires its share straight from the upstream, not via a daemon.
      nix.settings.substituters = lib.mkForce [ upstreamUrl ];
    };

    upstream = { ... }: {
      virtualisation.vlans = [ 2 ];
      virtualisation.memorySize = 1024;
      virtualisation.cores = 2;
      networking.firewall.enable = false;
      environment.systemPackages = [ pkgs.iproute2 ] ++ lib.optional probeLinks pkgs.iperf3;
      services.nginx = {
        enable = true;
        # "combined" plus the request's end time and duration, so each arm's narinfo and
        # NAR phases are timed on one clock, the direct arm's too.
        commonHttpConfig = ''
          log_format timed '$remote_addr - $remote_user [$time_local] "$request" '
                           '$status $body_bytes_sent "$http_referer" "$http_user_agent" '
                           '$msec $request_time';
          access_log /var/log/nginx/access.log timed;
        '';
        virtualHosts.cache = {
          default = true;
          root = upstreamCache;
        };
      };
    };
  };

  testScript = ''
    import hashlib
    import json
    import os
    import pathlib
    import re
    import shlex
    import time

    P = json.loads(r"""${paramsPy}""")
    C = json.loads(pathlib.Path("${closureManifest}").read_text())
    RUNS = P["runs"]
    UPSTREAM = "${upstreamUrl}"
    CONSUMER_WAN = "${ipWan 1}"
    STATE = "/var/lib/private/nix-p2p"
    ARMS = tuple(P["arms"])
    assert ARMS[0] == "direct", "vs-direct percentages need the direct arm first"
    # Journal substrings counted per run, to say where the time and the bytes went.
    MARKERS = {
        "consumer": {
            "narinfo_from_lan": "from_lan=true",
            "narinfo_from_upstream": "from_lan=false",
            "provider_discovered": "daemon: discovered",
            "p2p_miss_fallback": "daemon: p2p miss (",
            "nar_unreachable": "NAR fetch UNREACHABLE",
            "substitution_aborted": "daemon: substitution-aborted",
            "raw_from_upstream": "served from upstream nar/",
            "raw_upstream_404": "the upstream cannot back it",
            "raw_peer_no_headers": "peer sent no NAR headers within",
            "raw_peer_body_continued": "continuing from the upstream",
            "miss_no_live_holder": "no live LAN peer holds",
            "peer_marked_suspect": "slower than its RTT timeout; suspect",
            "nar_404": "status=404 correlated",
        },
        "peer": {
            "lan_metadata_published": "LAN custom metadata published",
            # The two serve paths log different completion lines.
            "nar_served_process": "two-pass bounded Bao regeneration completed",
            "nar_served_memory": "in-memory NAR served",
            "nar_served_lz4": "nar_codec=Lz4",
            "nar_served_raw": "nar_codec=Raw",
            "nar_served_zstd": "nar_codec=Zstd",
            # Which serve bound declined (serve_decline=debug names it).
            "declined_upload_rate": 'bound="upload_rate"',
            "declined_inflight_bytes": 'bound="inflight_bytes"',
            "declined_amplification": 'bound="amplification"',
            "declined_serve_count": "concurrent-serve ceiling full",
            "holdings_full_pushed": "LAN holdings full set pushed",
        },
    }

    start_all()
    upstream.wait_for_unit("nginx.service")
    for m in (consumer, peer):
        m.wait_for_unit("multi-user.target")
        m.wait_for_unit("nix-p2p-daemon.service")
        m.wait_until_succeeds("curl -sf http://127.0.0.1:8082/nix-cache-info", timeout=120)
    consumer.wait_until_succeeds(f"curl -sf {UPSTREAM}/nix-cache-info", timeout=60)

    def iface(m, prefix):
        out = m.succeed(f"ip -o -4 addr show | awk '$4 ~ /^{prefix}/ {{print $2}}'").split()
        assert len(out) == 1, f"{m.name}: want one interface on {prefix}, got {out}"
        return out[0]

    def ms(m, cmd):
        """Run cmd on m; return its wall time in integer ms, measured inside the VM."""
        out = m.succeed(
            f"s=$(date +%s%N); {cmd}; e=$(date +%s%N); echo $(( (e - s) / 1000000 ))"
        )
        return int(out.strip().splitlines()[-1])

    with subtest("shape the links"):
        rate_bit = P["upstream_bandwidth_bytes_per_s"] * 8
        upstream.succeed(
            f"tc qdisc replace dev {iface(upstream, '192.168.2.')} root netem "
            f"delay {P['upstream_rtt_ms']}ms rate {rate_bit}bit limit 1000000"
        )
        half_rtt_us = P["lan_rtt_ms"] * 500
        if half_rtt_us > 0:
            for m in (consumer, peer):
                m.succeed(f"tc qdisc replace dev {iface(m, '192.168.1.')} root netem delay {half_rtt_us}us")
        # Shaping is checked, not assumed: one narinfo-sized GET pays connect + request
        # (2 RTT), the biggest NAR is paced near the measured bandwidth.
        probe_ms = ms(consumer, f"curl -sf -o /dev/null {UPSTREAM}/nix-cache-info")
        assert probe_ms >= 2 * P["upstream_rtt_ms"], f"upstream RTT not applied: {probe_ms} ms"
        big = max(C["paths"], key=lambda p: p["file_size"])
        big_url = consumer.succeed(
            f"curl -sf {UPSTREAM}/{big['path'][11:43]}.narinfo | sed -n 's/^URL: //p'"
        ).strip()
        big_ms = ms(consumer, f"curl -sf -o /dev/null {UPSTREAM}/{big_url}")
        observed_bps = big["file_size"] * 1000 // max(big_ms, 1)
        want_bps = P["upstream_bandwidth_bytes_per_s"]
        assert observed_bps * 100 <= want_bps * 110, f"upstream faster than shaped: {observed_bps} B/s"
        assert observed_bps * 100 >= want_bps * 50, f"upstream far slower than shaped: {observed_bps} B/s"
        shaping_check = {
            "nix_cache_info_get_ms": probe_ms,
            "bandwidth_probe_bytes": big["file_size"],
            "bandwidth_probe_ms": big_ms,
            "bandwidth_observed_bytes_per_s": observed_bps,
        }
        lan_probe = consumer.succeed("ping -c 5 -q ${ipLan 2} | tail -1").strip()
        print(f"shaping: {shaping_check}; LAN ping: {lan_probe}")

    with subtest("the measured set: closure paths not in the consumer's system closure"):
        all_paths = sorted(p["path"] for p in C["paths"])
        for m in (consumer, peer):
            m.succeed("cat > /tmp/closure <<'EOF'\n" + "\n".join(all_paths) + "\nEOF")
        fetched = set(consumer.succeed(
            "nix-store --check-validity --print-invalid $(cat /tmp/closure)"
        ).split())
        assert len(fetched) >= P["min_fetched"], f"only {len(fetched)} closure paths to fetch"
        consumer.succeed("cat > /tmp/fetched <<'EOF'\n" + "\n".join(sorted(fetched)) + "\nEOF")
        peer_missing = set(peer.succeed(
            "nix-store --check-validity --print-invalid $(cat /tmp/closure)"
        ).split())
        assert peer_missing == fetched, "peer and consumer system closures differ on the closure"
        by_path = {p["path"]: p for p in C["paths"]}
        fetched_file_bytes = sum(by_path[p]["file_size"] for p in fetched)
        fetched_nar_bytes = sum(by_path[p]["nar_size"] for p in fetched)

        # Dependencies first; any prefix of this order is reference-closed.
        def dependency_order(paths):
            names = {pathlib.PurePath(p).name: p for p in paths}
            deps = {p: {names[r] for r in by_path[p]["references"] if r in names} for p in paths}
            order, done = [], set()
            while len(order) < len(paths):
                ready = sorted(p for p in paths if p not in done and deps[p] <= done)
                assert ready, "reference cycle in the closure"
                order += ready
                done |= set(ready)
            return order

        order = dependency_order(fetched)
        half = order[: len(order) // 2]
        half_file_bytes = sum(by_path[p]["file_size"] for p in half)

    def assert_store(want_valid):
        invalid = consumer.succeed("nix-store --check-validity --print-invalid $(cat /tmp/fetched)").split()
        if want_valid:
            assert not invalid, f"{len(invalid)} closure paths missing after realise"
        else:
            assert len(invalid) == len(fetched), "consumer store not fresh before realise"

    def fresh_store():
        # Exit status is not the oracle (deleting already-invalid paths may fail);
        # the validity check right after is. Nix keeps a path that a running process has
        # open (a daemon verifying what was just fetched), so retry for a while.
        for _ in range(60):
            consumer.execute("NIX_REMOTE=daemon nix-store --delete $(cat /tmp/fetched) >/dev/null 2>&1")
            invalid = consumer.succeed(
                "nix-store --check-validity --print-invalid $(cat /tmp/fetched)"
            ).split()
            if len(invalid) == len(fetched):
                break
            consumer.sleep(2)
        assert_store(False)

    trash = [0]

    def set_aside(m, path):
        trash[0] += 1
        m.succeed(f"mkdir -p /root/trash; if [ -e {path} ]; then mv {path} /root/trash/{trash[0]}; fi")

    def fresh_nix_narinfo_cache():
        consumer.succeed("systemctl stop nix-daemon.socket nix-daemon.service")
        set_aside(consumer, "/root/.cache/nix")
        consumer.succeed("systemctl start nix-daemon.socket")

    def fresh_p2p_narinfo_cache():
        consumer.succeed("systemctl stop nix-p2p-daemon.service")
        set_aside(consumer, f"{STATE}/narinfo")
        consumer.succeed("systemctl start nix-p2p-daemon.service")
        consumer.wait_until_succeeds("curl -sf http://127.0.0.1:8082/nix-cache-info", timeout=60)

    canary = [0]
    REACHABLE_TIMEOUT_NS = 60 * 1_000_000_000

    def wait_holdings():
        """Require an accepted holdings exchange in this consumer invocation and a live LAN link."""
        start = time.monotonic_ns()
        check = (
            "id=$(systemctl show -p InvocationID --value nix-p2p-daemon.service); "
            "journalctl _SYSTEMD_INVOCATION_ID=$id -o cat --no-pager "
            "| grep 'LAN holdings received' | grep -Eq 'ack=[1-9]' && "
            "ss -Htn state established '( sport = :4001 or dport = :4001 )' "
            "| grep -F '192.168.1.2:'"
        )
        while time.monotonic_ns() - start < 60_000_000_000:
            if consumer.execute(check)[0] == 0:
                return (time.monotonic_ns() - start) // 1_000_000
            consumer.sleep(1)
        return None

    def wait_peer_reachable():
        """ms until the consumer resolves a peer-only canary via the peer; None on timeout.

        The canary is a store path only the peer holds, so its narinfo can only come from
        the peer's LAN metadata. A fresh path per poll, because 404s are cached.
        """
        if P["parity"]:
            return wait_holdings()
        start = time.monotonic_ns()
        while time.monotonic_ns() - start < REACHABLE_TIMEOUT_NS:
            canary[0] += 1
            path = peer.succeed(
                f"echo canary-{canary[0]} > /tmp/canary && nix-store --add /tmp/canary"
            ).strip()
            rc, _ = consumer.execute(
                f"curl -sf -o /dev/null --max-time 30 http://127.0.0.1:8082/{path[11:43]}.narinfo"
            )
            if rc == 0:
                return (time.monotonic_ns() - start) // 1_000_000
            consumer.sleep(1)
        return None

    def access_log_lines():
        return int(upstream.succeed("wc -l < /var/log/nginx/access.log").strip())

    def upstream_gets_since(start):
        log = upstream.succeed(f"tail -n +{start + 1} /var/log/nginx/access.log")
        lines = [l for l in log.splitlines() if l.startswith(CONSUMER_WAN + " ")]
        # nginx "combined": ... "GET /nar/x HTTP/1.1" 200 <bytes> "<referer>" "<agent>".
        # Nix's curl names itself (".. Nix/2.x"); the daemon sends no User-Agent.
        def nar_bytes(l):
            fields = l.split('"')[2].split()
            return int(fields[1]) if len(fields) > 1 and fields[1].isdigit() else 0
        nars = [l for l in lines if " /nar/" in l]
        by_daemon = [l for l in nars if " Nix/" not in l]
        # Fingerprint the multiset, preserving retries but ignoring concurrent arrival order.
        nix_paths = sorted(l.split('"')[1].split()[1] for l in nars if " Nix/" in l)
        # Trailing "$msec $request_time" (seconds, 3 decimals) as integer ms; a request
        # started at its end minus its duration.
        def to_ms(v):
            return int(v.replace(".", "")) if re.fullmatch(r"[0-9]+[.][0-9]{3}", v) else None
        def end_start_ms(l):
            tail = l.rsplit('"', 1)[1].split()
            if len(tail) != 2 or to_ms(tail[0]) is None or to_ms(tail[1]) is None:
                return None
            end = to_ms(tail[0])
            return end, end - to_ms(tail[1])
        def span(subset):
            times = [t for t in map(end_start_ms, subset) if t is not None]
            if not times:
                return None
            return {"first_start": min(st for _, st in times), "last_end": max(e for e, _ in times)}
        spans = {"narinfo": span([l for l in lines if ".narinfo " in l]), "nar": span(nars)}
        base = min((v["first_start"] for v in spans.values() if v), default=None)
        phases = {
            f"{k}_{edge}_ms": v[edge] - base
            for k, v in spans.items() if v and base is not None
            for edge in ("first_start", "last_end")
        }
        return {
            **phases,
            "narinfo": sum(".narinfo " in l for l in lines),
            "nar": len(nars),
            "nar_via_daemon": len(by_daemon),
            "nix_paths_sha256": hashlib.sha256(json.dumps(nix_paths).encode()).hexdigest(),
            "nar_bytes_via_daemon": sum(nar_bytes(l) for l in by_daemon),
            "nar_bytes_by_nix": sum(nar_bytes(l) for l in nars if " Nix/" in l),
        }

    def journal_cursor(m):
        out = m.succeed("journalctl -u nix-p2p-daemon -n 0 --show-cursor --no-pager")
        return out.strip().rsplit("-- cursor: ", 1)[1]

    def journal_counts(m, cursor):
        log = m.succeed(
            f"journalctl -u nix-p2p-daemon -o cat --no-pager --after-cursor='{cursor}'"
        )
        counts = {k: log.count(v) for k, v in MARKERS[m.name].items()}
        if m.name == "peer":
            completed = counts["nar_served_memory"] + counts["nar_served_process"]
            # Memory responses only report byte counts at debug level.
            sizes = re.findall(r"exchange_protocol_bytes=([0-9]+)", log)
            counts["peer_exchange_bytes"] = sum(map(int, sizes)) if len(sizes) == completed else None
            assert counts["nar_served_raw"] + counts["nar_served_zstd"] + counts["nar_served_lz4"] == completed, (
                f"missing or duplicate codec observations: {counts}"
            )
        return counts

    def daemon_usage(m):
        """(CPU ms, current bytes, peak bytes) of the nix-p2p daemon unit, from systemd."""
        out = m.succeed(
            "systemctl show nix-p2p-daemon -p CPUUsageNSec -p MemoryCurrent -p MemoryPeak"
        )
        props = dict(line.split("=", 1) for line in out.splitlines() if "=" in line)
        num = lambda k: int(props[k]) if props.get(k, "").isdigit() else -1
        cpu = num("CPUUsageNSec")
        return (cpu // 1_000_000 if cpu >= 0 else -1), num("MemoryCurrent"), num("MemoryPeak")

    def realise_once(arm):
        fresh_store()
        reachable_ms = None
        if arm != "direct":
            reachable_ms = wait_peer_reachable()
            # Only a peer that was frozen before may stay unreachable; that is a result.
            if reachable_ms is None and arm != "frozen":
                raise Exception(f"arm {arm}: consumer cannot reach the peer")
            # The LAN shaping only holds if libp2p talks over vlan 1 (mDNS also
            # advertises the peer's vlan-2 address).
            links = consumer.succeed(
                "ss -Htn state established '( sport = :4001 or dport = :4001 )' | awk '{print $4}'"
            ).split()
            assert all(a.startswith("192.168.1.") for a in links), f"libp2p off the LAN: {links}"
        if arm == "frozen":
            peer.succeed("systemctl kill --signal=SIGSTOP nix-p2p-daemon.service")
        opt = f"--option substituters {UPSTREAM}" if arm == "direct" else ""
        log_start = access_log_lines()
        cursors = {m: journal_cursor(m) for m in (consumer, peer)}
        usage_before = {m: daemon_usage(m) for m in (consumer, peer)}
        try:
            took = ms(consumer,
                f"NIX_REMOTE=daemon nix-store --realise {opt} {C['root']} >/dev/null 2>/tmp/realise.log "
                "|| { tail -50 /tmp/realise.log >&2; exit 1; }")
        finally:
            if arm == "frozen":
                peer.succeed("systemctl kill --signal=SIGCONT nix-p2p-daemon.service")
        assert_store(True)
        usage = {}
        for m in (consumer, peer):
            cpu, mem, peak = daemon_usage(m)
            usage[m.name] = {
                "daemon_cpu_ms": cpu - usage_before[m][0] if cpu >= 0 and usage_before[m][0] >= 0 else None,
                "daemon_memory_bytes": mem,
                "daemon_memory_peak_bytes": peak,
            }
        return {
            "ms": took,
            "daemon_usage": usage,
            "peer_reachable_wait_ms": reachable_ms,
            "upstream_gets": upstream_gets_since(log_start),
            "journal": {m.name: journal_counts(m, c) for m, c in cursors.items()},
        }

    def median(values):
        ordered = sorted(values)
        return ordered[(len(ordered) - 1) // 2]

    def published_paths():
        out = peer.succeed(
            "journalctl -u nix-p2p-daemon -o cat --no-pager | grep -E 'LAN (custom|verified) metadata published' || true"
        )
        return set(re.findall(r"path=(/nix/store/\S+)", out))

    def invalid_on_peer(paths):
        out = peer.succeed(
            "nix-store --check-validity --print-invalid " + " ".join(paths) + " 2>/dev/null || true"
        )
        return set(out.split())

    def peer_holds(paths):
        """Give the peer `paths`; return ms until its daemon has published every new path.

        A real holder has had its paths for a while; this lets the peer's daemon finish
        what it does on new store paths (TASK-335: index, verify, announce) before the arm
        is measured, and records how long that took. Done when every closure path the peer
        did not have before is logged as published (TASK-353: a quiet gap alone ended inside
        a slow admission under load), or 60 s pass without a new publication (a path that
        failed to publish), or 600 s in all.
        """
        if not paths:
            return 0
        new = invalid_on_peer(order)
        peer.succeed("nix-store --realise " + " ".join(paths) + " >/dev/null 2>&1")
        new -= invalid_on_peer(order)
        start = time.monotonic_ns()
        last_change = start
        seen = published_paths() & new
        while seen != new:
            if time.monotonic_ns() - last_change > 60_000_000_000:
                print(f"peer_holds: {len(new - seen)} of {len(new)} paths never published")
                break
            if time.monotonic_ns() - start > 600_000_000_000:
                break
            peer.sleep(1)
            now = published_paths() & new
            if now != seen:
                seen, last_change = now, time.monotonic_ns()
        return (time.monotonic_ns() - start) // 1_000_000

    restart_samples = []

    def restart_supplier():
        start = time.monotonic_ns()
        peer.succeed("systemctl restart nix-p2p-daemon.service")
        peer.wait_until_succeeds(
            "id=$(systemctl show -p InvocationID --value nix-p2p-daemon.service); "
            "journalctl _SYSTEMD_INVOCATION_ID=$id -o cat --no-pager "
            "| grep -F 'LAN store index built'", timeout=180
        )
        settled = (time.monotonic_ns() - start) // 1_000_000
        if P["checkRestartLookups"]:
            from collections import Counter
            queries = Counter(peer.succeed("cat /var/lib/nix-p2p/restart-lookups").splitlines())
            checked = [queries[path] for path in order if queries[path]]
            assert len(checked) > len(order) // 2, "restart did not revalidate a majority of the closure"
            # Measure both ends on the guest monotonic clock. The test driver's
            # one-second readiness polling is too coarse for this comparison.
            launched = int(peer.succeed("systemctl show -p ExecMainStartTimestampMonotonic --value nix-p2p-daemon.service"))
            event = json.loads(peer.succeed(
                "id=$(systemctl show -p InvocationID --value nix-p2p-daemon.service); "
                "journalctl _SYSTEMD_INVOCATION_ID=$id -o json --no-pager --grep='LAN store index built' -n 1"
            ))
            elapsed_us = int(event["__MONOTONIC_TIMESTAMP"]) - launched
            assert elapsed_us > 0 and launched > 0
            restart_samples.append({"index_us": elapsed_us, "lookups": dict(Counter(checked))})
            print(f"Restart sample: {restart_samples[-1]}")
            expected = 2 if P["releaseControl"] else 1
            assert set(checked) == {expected}, f"unexpected keyless restart lookups: {dict(Counter(checked))}"
        return settled

    results = {}
    settle_ms = {}
    for arm in ARMS:
        if arm == "half":
            settle_ms[arm] = peer_holds(half)
        elif arm == "restarted":
            settle_ms[arm] = restart_supplier()
            peer.succeed("nix-store --check-validity " + " ".join(order))
        elif arm == "full":
            settle_ms[arm] = peer_holds(order)
            peer.succeed("nix-store --check-validity " + " ".join(order))
            missing = set(order) - published_paths()
            if not P["parity"]:
                assert not missing, f"Full peer missing {len(missing)} announcements"
            print(f"Full peer verified {len(order)} paths, {len(missing)} missing announcements")
        with subtest(f"arm {arm}"):
            cold, warm, paired = [], [], []
            def direct_cold():
                fresh_nix_narinfo_cache()
                paired.append(realise_once("direct"))
            for i in range(RUNS):
                # Alternate the pair order so the leg that runs second (after the other
                # leg's store churn and writeback) is not always nix-p2p.
                pair = P["paired_cold"] and arm != "direct"
                if pair and i % 2 == 0:
                    direct_cold()
                fresh_nix_narinfo_cache()
                if arm != "direct":
                    fresh_p2p_narinfo_cache()
                cold.append(realise_once(arm))
                if pair and i % 2 == 1:
                    direct_cold()
            consumer.succeed("test -n \"$(find /root/.cache/nix -name 'binary-cache-v*.sqlite')\"")
            for _ in range(RUNS):
                warm.append(realise_once(arm))
            if arm in ("full", "restarted"):
                # Outside timed runs. Even when the LAN has every path,
                # the origin's signatures must survive transport rewriting.
                name = C["root"][11:43] + ".narinfo"
                original = consumer.succeed(f"curl -sf {UPSTREAM}/{name}")
                served = consumer.succeed(f"curl -sf http://127.0.0.1:8082/{name}")
                def signatures(text):
                    return sorted(line for line in text.splitlines() if line.startswith("Sig: "))
                expected = signatures(original)
                assert expected and signatures(served) == expected, "peer replaced upstream signature"
            results[arm] = {
                "cold_runs": cold,
                "warm_runs": warm,
                "cold_median_ms": median([r["ms"] for r in cold]),
                "warm_median_ms": median([r["ms"] for r in warm]),
            }
            if paired:
                ratios = [c["ms"] * 100 // d["ms"] for c, d in zip(cold, paired)]
                results[arm]["paired_direct_cold_runs"] = paired
                results[arm]["paired_cold_pcts"] = ratios
                results[arm]["paired_cold_pct"] = median(ratios)
                print(f"arm {arm}: paired cold % of direct per round {ratios}, median {median(ratios)}")
            print(f"arm {arm}: {results[arm]}")

    if P["parity"]:
        failures = []
        for arm in ("full", "restarted"):
            for phase in ("cold_runs", "warm_runs"):
                requests = [r["upstream_gets"]["nar"] for r in results[arm][phase]]
                if median(requests) >= len(fetched) // 2:
                    failures.append((arm, phase, requests))
        assert not failures, f"full LAN store failed to offload a majority of NARs: {failures}"

    link_probe = None
    if P["probe_links"]:
        with subtest("link probe"):
            peer_holds(order)

            def iperf(server, server_ip, streams):
                server.succeed("iperf3 -s -D -1 >/dev/null 2>&1; sleep 1")
                out = json.loads(consumer.succeed(
                    f"iperf3 -c {server_ip} -R -t 5 -P {streams} -J"
                ))
                return int(out["end"]["sum_received"]["bits_per_second"]) // 8

            def peer_nar_ms(paths):
                """ms to pull these NARs through the consumer daemon's peer path, in parallel."""
                fresh_p2p_narinfo_cache()
                assert wait_peer_reachable() is not None, "probe: peer not reachable"
                # A canary can precede the holdings push. Even after it arrives,
                # cost-based routing can legitimately retain compressed metadata.
                # Preflight the same paths in every leg. Never retry a timed body.
                started = time.monotonic_ns()
                metadata = {}
                compressed = {}
                for attempt in range(4):
                    for path in largest:
                        if path in metadata:
                            continue
                        text = consumer.succeed(
                            f"curl -sf --max-time 5 http://127.0.0.1:8082/{path[11:43]}.narinfo"
                        )
                        if "Compression: none" in text.splitlines():
                            metadata[path] = text
                        else:
                            compressed[path] = text
                    if all(p in metadata for p in paths):
                        break
                    if attempt < 3:
                        consumer.sleep(1)
                ready_ms = (time.monotonic_ns() - started) // 1_000_000
                unavailable = [p for p in paths if p not in metadata]
                if unavailable:
                    # Only an intact upstream answer qualifies as a routing
                    # decision. Missing or malformed metadata fails the test.
                    for path in unavailable:
                        original = consumer.succeed(
                            f"curl -sf --max-time 5 {UPSTREAM}/{path[11:43]}.narinfo"
                        )
                        absolute = original.replace("\nURL: nar/", f"\nURL: {UPSTREAM}/nar/", 1)
                        assert compressed[path] in (original, absolute), f"unexpected narinfo for {path}"
                    return {
                        "metadata_ready_ms": ready_ms, "upstream_selected": unavailable,
                        "peer_only": False, "elapsed_ms": None, "per_path_ms": [],
                    }
                # Keep the payload streaming. Only sizes, hashes and times reach disk.
                commands = [
                    "set -eo pipefail", "tmp=$(mktemp -d)", "trap 'rm -rf -- \"$tmp\"' EXIT",
                    "start=$(date +%s%N)", "pids=()",
                ]
                for i, p in enumerate(paths):
                    text = metadata[p]
                    url = [l for l in text.splitlines() if l.startswith("URL: ")][0][5:]
                    assert url.startswith("nar/"), url
                    size, digest = by_path[p]["nar_size"], by_path[p]["nar_hash"]
                    endpoint = shlex.quote("http://127.0.0.1:8082/" + url)
                    commands.extend([
                        "(",
                        f"curl -gsf --max-time 120 --max-filesize {size} -w '%{{stderr}}%{{size_download}}' "
                        f"{endpoint} 2>$tmp/{i}.size | sha256sum >$tmp/{i}.hash",
                        f"test $(cat $tmp/{i}.size) = {size}",
                        f"grep -q '^{digest} ' $tmp/{i}.hash",
                        f"echo $(( ($(date +%s%N) - start) / 1000000 )) >$tmp/{i}.ms",
                        ") &", "pids+=($!)",
                    ])
                commands.extend([
                    "failed=0",
                    "for pid in \"''${pids[@]}\"; do wait \"$pid\" || failed=1; done",
                    "test $failed = 0",
                    "cat $tmp/*.ms",
                ])
                start, cursor = access_log_lines(), journal_cursor(peer)
                client_cursor = journal_cursor(consumer)
                times = list(map(int, consumer.succeed("\n".join(commands)).split()))
                assert len(times) == len(paths), times
                # Sample journals outside the timer. Incomplete evidence disqualifies a leg.
                consumer.sleep(1)
                log = consumer.succeed(
                    f"journalctl -u nix-p2p-daemon -o cat --no-pager --after-cursor='{client_cursor}'"
                )
                sizes = sorted(int(n) for n, total in re.findall(
                    r"RAW-PEER-BODY bytes=([0-9]+) nar_size=([0-9]+)", log
                ) if n == total)
                fallback = any(MARKERS["consumer"][k] in log for k in (
                    "raw_from_upstream", "raw_peer_body_continued", "raw_peer_no_headers"
                ))
                upstream_requests = upstream_gets_since(start)
                counts = journal_counts(peer, cursor)
                served = counts["nar_served_raw"] + counts["nar_served_zstd"] + counts["nar_served_lz4"]
                return {
                    "metadata_ready_ms": ready_ms,
                    "elapsed_ms": max(times), "per_path_ms": times,
                    "peer_raw": counts["nar_served_raw"], "upstream": upstream_requests,
                    "peer_exchange_bytes": counts["peer_exchange_bytes"],
                    "peer_codecs": {k: counts["nar_served_" + k] for k in ("raw", "lz4", "zstd")},
                    "complete_peer_sizes": sizes, "fallback_observed": fallback,
                    "peer_only": (
                        served == len(paths) and upstream_requests["nar"] == 0 and not fallback
                        and sizes == sorted(by_path[p]["nar_size"] for p in paths)
                    ),
                }

            largest = sorted(fetched, key=lambda p: -by_path[p]["nar_size"])[:8]
            alone = peer_nar_ms(largest[:1])
            seven = peer_nar_ms(largest[1:])
            together = peer_nar_ms(largest)
            link_probe = {
                "lan_iperf_1_stream_bytes_per_s": iperf(peer, "${ipLan 2}", 1),
                "lan_iperf_8_streams_bytes_per_s": iperf(peer, "${ipLan 2}", 8),
                "upstream_iperf_1_stream_bytes_per_s": iperf(upstream, "${ipWan 3}", 1),
                "upstream_iperf_8_streams_bytes_per_s": iperf(upstream, "${ipWan 3}", 8),
                "peer_nar_largest_bytes": by_path[largest[0]]["nar_size"],
                "peer_nar_largest_ms": alone["elapsed_ms"] if alone["peer_only"] else None,
                "peer_nar_next7_bytes": sum(by_path[p]["nar_size"] for p in largest[1:]),
                "peer_nar_next7_parallel_ms": seven["elapsed_ms"] if seven["peer_only"] else None,
                "paths": largest,
                "alone": alone, "next_seven": seven, "together": together,
            }
            print(f"link probe: {link_probe}")

    if P["checkRestartLookups"]:
        # Additional restarts come after all transfers to avoid priming their caches.
        for _ in range(4):
            restart_supplier()
            peer.sleep(1)

    direct = results["direct"]
    for arm, r in results.items():
        r["cold_vs_direct_pct"] = r["cold_median_ms"] * 100 // direct["cold_median_ms"]
        r["warm_vs_direct_pct"] = r["warm_median_ms"] * 100 // direct["warm_median_ms"]

    report = {
        "params": P,
        "closure": {
            "attr": P["closure_attr"],
            "root": C["root"],
            "paths_total": len(C["paths"]),
            "paths_fetched": len(fetched),
            "fetched_file_bytes": fetched_file_bytes,
            "fetched_nar_bytes": fetched_nar_bytes,
            "half_paths": len(half),
            "half_file_bytes": half_file_bytes,
        },
        "shaping_check": shaping_check,
        "link_probe": link_probe,
        "peer_settle_ms": settle_ms,
        "restart_samples": restart_samples,
        "lan_ping_summary": lan_probe,
        "arms": results,
    }
    rows = [
        f"VM tournament: {P['closure_attr']} ({len(fetched)} paths fetched, "
        f"{fetched_file_bytes // 2**20} MiB compressed); upstream RTT {P['upstream_rtt_ms']} ms, "
        f"{P['upstream_bandwidth_bytes_per_s'] // 1000} kB/s; LAN RTT {P['lan_rtt_ms']} ms; "
        f"median of {RUNS}",
        f"{'arm':<8} {'cold ms':>9} {'warm ms':>9} {'cold vs direct':>15} {'warm vs direct':>15} "
        f"{'NARs upstream c/w':>18} {'NARs peer c/w':>14} {'peer reachable c/w':>19} "
        f"{'daemon up KiB c/w':>18} {'CPU ms consumer c/w':>20} {'CPU ms peer c/w':>16}",
    ]

    def median_pair(r, pick):
        return "/".join(str(median([pick(x) for x in r[k]])) for k in ("cold_runs", "warm_runs"))

    for arm, r in results.items():
        up = median_pair(r, lambda x: x["upstream_gets"]["nar"])
        lan = median_pair(r, lambda x: x["journal"]["peer"]["nar_served_process"]
                          + x["journal"]["peer"]["nar_served_memory"])
        reach = "/".join(
            str(sum(x["peer_reachable_wait_ms"] is not None for x in r[k])) + f" of {RUNS}"
            for k in ("cold_runs", "warm_runs")
        ) if arm != "direct" else "-"
        via = median_pair(r, lambda x: x["upstream_gets"]["nar_bytes_via_daemon"] // 1024)
        cpu = {
            n: median_pair(r, lambda x, n=n: x["daemon_usage"][n]["daemon_cpu_ms"] or 0)
            for n in ("consumer", "peer")
        }
        rows.append(
            f"{arm:<8} {r['cold_median_ms']:>9} {r['warm_median_ms']:>9} "
            f"{str(r['cold_vs_direct_pct']) + '%':>15} {str(r['warm_vs_direct_pct']) + '%':>15} "
            f"{up:>18} {lan:>14} {reach:>19} {via:>18} {cpu['consumer']:>20} {cpu['peer']:>16}"
        )
    table = "\n".join(rows)
    print(table)
    out = pathlib.Path(os.environ["out"])
    for m in (consumer, peer):
        (out / f"{m.name}-nix-p2p.log").write_text(
            m.succeed("journalctl -u nix-p2p-daemon -o short-monotonic --no-pager")
        )
    (out / "results.json").write_text(json.dumps(report, indent=1, sort_keys=True) + "\n")
    (out / "results.txt").write_text(table + "\n")
  '';
}
