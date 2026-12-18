#!/usr/bin/env python3
"""Gate: the module's additive substituter wiring never names a cache TWICE.

Evaluates `nixosModules.nix-p2p` into a real config and inspects
`config.nix.settings.substituters` (the merged list, so the NixOS default
cache.nixos.org entry is IN the scan):

  * DEFAULT upstream (`https://cache.nixos.org`): the list contains the daemon
    substituter exactly ONCE and cache.nixos.org exactly ONCE (the NixOS
    default entry - the module must NOT re-add it as a `?priority=50` fallback,
    which would cost an extra nix-cache-info fetch and a duplicate fallback 404
    on every miss).

  * CUSTOM upstream: the daemon entry exactly once AND the explicit
    `?priority=50` fallback exactly once - a daemon-off boot must still
    substitute somewhere (the module's additive boot invariant).

  * SELF-TEST (module DISABLED): the daemon entry is ABSENT - this exercises
    the ABSENCE-detection path, proving the real scan would fail if the
    module's `nix.settings.substituters` assignment were removed.

Fail-closed: any eval error, missing entry or duplicate entry is a hard error.
No floats.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DAEMON_SUBSTITUTER = "http://127.0.0.1:8082?priority=10"
DEFAULT_CACHE = "https://cache.nixos.org"
CUSTOM_UPSTREAM = "https://cache.example.org"


def nix_eval(
    enable: bool, upstream: str, *, relay: bool = False, reject_loop: bool = False
) -> list[str]:
    """Eval the nix-p2p NixOS module's merged nix.settings.substituters into
    JSON, with the module merged into a minimal host config. Returns the
    substituter URL list (the NixOS default entries included)."""
    # Pass the module and the host attrs as SEPARATE NixOS modules so the
    # module system DEEP-merges them (a shallow `//` would clobber the nested
    # `services` attr and drop `services.nix-p2p.enable`).
    expr = f"""
      let
        flake = builtins.getFlake (toString {json.dumps(str(REPO))});
        nixpkgs = flake.inputs.nixpkgs;
        cfg = (nixpkgs.lib.nixosSystem {{
          system = "x86_64-linux";
          modules = [
            flake.nixosModules.nix-p2p
            ({{ ... }}: {{
              boot.loader.grub.enable = false;
              fileSystems."/" = {{ device = "none"; fsType = "tmpfs"; }};
              system.stateVersion = "24.05";
              nixpkgs.hostPlatform = "x86_64-linux";
              services.nix-p2p.enable = {str(enable).lower()};
              services.nix-p2p.package = nixpkgs.legacyPackages.x86_64-linux.hello;
              services.nix-p2p.upstream = {json.dumps(upstream)};
              services.nix-p2p.upstreamRelay.enable = {str(relay).lower()};
            }})
          ];
        }}).config;
      in {{
        substituters = cfg.nix.settings.substituters;
        failures = map (a: a.message) (builtins.filter (a: !a.assertion) cfg.assertions);
      }}
    """
    proc = subprocess.run(
        ["nix", "eval", "--impure", "--json", "--expr", expr],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        sys.exit(
            f"FAIL check-nixos-substituters: nix eval errored:\n{proc.stderr.strip()}"
        )
    result = json.loads(proc.stdout)
    failures = result["failures"]
    if reject_loop:
        if not any("services.nix-p2p.upstream " in msg for msg in failures):
            sys.exit(
                f"FAIL SEC-38: missing self-loop assertion for {upstream}, relay={relay}, {failures=}"
            )
    elif failures:
        sys.exit(
            f"FAIL: unexpected assertions for {upstream}, relay={relay}, {failures=}"
        )
    return result["substituters"]


def self_loop_scan() -> None:
    # 8083 can host an unrelated local cache when the relay is disabled.
    nix_eval(True, "http://127.0.0.1:8083")
    nix_eval(True, "http://127.0.0.1:8083", relay=True, reject_loop=True)
    nix_eval(True, "http://localhost:8082", relay=True, reject_loop=True)
    nix_eval(True, "http://127.0.0.1:8082", reject_loop=True)
    nix_eval(True, "http://10.1.2.3:8082")
    nix_eval(True, "http://[2001:db8::7]:8082")
    for mapped in ("::ffff:127.0.0.1", "::ffff:7f00:1", "[::ffff:7f00:1]"):
        nix_eval(True, f"http://{mapped}:8082", reject_loop=True)
    for alias in ("2130706433", "0x7f000001", "0177.0.0.1", "127.1"):
        nix_eval(True, f"http://{alias}:8082", reject_loop=True)
    for host in ("127.0.0.1", "http://0.0.0.0"):
        nix_eval(True, f"{host}:8082", reject_loop=True)
        nix_eval(True, f"{host}:8083", relay=True, reject_loop=True)
        nix_eval(True, f"{host}:8083")


def names(substituters: list[str], host: str) -> list[str]:
    """Entries whose URL HOST is exactly `host` - the query string
    (`?priority=...`) is part of the entry, so a re-added cache.nixos.org
    fallback with a priority param still NAMES the same cache."""
    pat = re.compile(r"^https?://([^/?#]+)")
    out = []
    for s in substituters:
        m = pat.match(s)
        if m is not None and m.group(1) == host:
            out.append(s)
    return out


def count(substituters: list[str], entry: str) -> int:
    return sum(1 for s in substituters if s == entry)


def self_test() -> None:
    # Module DISABLED -> no daemon entry at all (the module's substituter wiring
    # is mkIf'd off). This proves the check DETECTS absence; if someone removed
    # the module's `nix.settings.substituters` assignment, the enabled scans below
    # would see the same absence and FAIL.
    subs = nix_eval(enable=False, upstream=DEFAULT_CACHE)
    if count(subs, DAEMON_SUBSTITUTER):
        sys.exit(
            f"FAIL self-test: with the module disabled the daemon substituter must be "
            f"absent, got {subs}"
        )
    print(
        "  self-test [PASS] module-disabled config omits the daemon substituter (absence detected)"
    )


def default_upstream_scan() -> None:
    subs = nix_eval(enable=True, upstream=DEFAULT_CACHE)
    n_daemon = count(subs, DAEMON_SUBSTITUTER)
    naming_default = names(subs, "cache.nixos.org")
    if n_daemon != 1:
        sys.exit(
            f"FAIL: default-upstream config must list the daemon substituter exactly once, "
            f"got {n_daemon} in {subs}"
        )
    if len(naming_default) != 1:
        sys.exit(
            f"FAIL: default-upstream config must name cache.nixos.org exactly ONCE (the NixOS "
            f"default entry) - a second entry means the module re-added the upstream as a "
            f"substituter: {naming_default}"
        )
    # The single entry must be the NixOS DEFAULT entry: same HOST, and carrying
    # no query string - the module's dropped fallback would be a `?priority=50`
    # copy. (nixpkgs may render the default with or without a trailing `/`, so
    # only the prefix and the absence of a query param are pinned.)
    got = naming_default[0]
    if "?" in got or not got.startswith(DEFAULT_CACHE):
        sys.exit(
            f"FAIL: the single cache.nixos.org entry must be the bare NixOS default, got "
            f"{got!r} in {subs}"
        )
    print(
        f"  [PASS] default upstream: daemon once + cache.nixos.org once (the NixOS default): {subs}"
    )


def custom_upstream_scan() -> None:
    fallback = f"{CUSTOM_UPSTREAM}?priority=50"
    subs = nix_eval(enable=True, upstream=CUSTOM_UPSTREAM)
    n_daemon = count(subs, DAEMON_SUBSTITUTER)
    n_fallback = count(subs, fallback)
    if n_daemon != 1:
        sys.exit(
            f"FAIL: custom-upstream config must list the daemon substituter exactly once, "
            f"got {n_daemon} in {subs}"
        )
    if n_fallback != 1:
        sys.exit(
            f"FAIL: custom-upstream config must list the explicit fallback ({fallback!r}) "
            f"exactly once - a daemon-off boot needs it - got {n_fallback} in {subs}"
        )
    # The NixOS default (cache.nixos.org) legitimately coexists here: it is a
    # THIRD, DISTINCT cache - only the same-URL/same-host case is a duplicate.
    print(f"  [PASS] custom upstream: daemon once + fallback {fallback!r} once: {subs}")


def main() -> None:
    args = sys.argv[1:]
    if args == ["--self-test"]:
        self_test()
        return
    if args:
        sys.exit(f"usage: {sys.argv[0]} [--self-test]")
    self_test()
    default_upstream_scan()
    custom_upstream_scan()
    self_loop_scan()
    print("check-nixos-substituters: OK")


if __name__ == "__main__":
    main()
