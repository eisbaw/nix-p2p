#!/usr/bin/env python3
"""E2E container harness: the canonical `just e2e-scenario` (task-5).

Drives the real chain under test - client(real nix) -> daemon -> testproxy ->
mock-origin - inside a rootless podman POD (host-verified: no Docker daemon;
podman-compose too partial to trust), and asserts the TESTING.md oracles. One
image, four roles (see flake `e2e-image`), selected by the command each
container runs; all roles share the pod's loopback so the binary defaults
(daemon 8082 <- testproxy 8081 <- origin 8080) chain with no reconfiguration.

Reusability (this is FOUNDATIONAL infra - tasks 6/7/9/11 build on it):
  * `Pod` is a context manager that stands up origin+testproxy+(daemon),
    publishes their ports to the host for host-side oracles, and exposes
    `client_run` / `client_daemon_run` / `proxy_reset` / `proxy_stats` /
    `proxy_faults` / `kill` / `exec`. A scenario is a plain function that takes
    a `Ctx` and an `expect` callback.
  * task-6 (operator journey): call `Pod(...).client_run(...)` and narrate.
  * task-7 (crash injection): `Pod.kill("daemon")` mid-transfer; see NOTE there.
  * task-9 (egress/gap oracles): `Pod.proxy_stats()` / `proxy_log()` are the
    ground-truth counters; `record['gap_ms']` is the narinfo->nar gap.
  * task-11 (chain N daemons): `Pod(..., daemon_chain=N)` runs
    client -> daemon-1 -> daemon-2 -> ... -> daemon-N -> testproxy -> origin,
    each daemon on its own in-pod port (8082, 8083, ...) with a host port
    published per hop (18082, 18083, ...) so per-entry-point oracles run
    host-side. The long-chain scenarios assert S1 at depth, per-hop request
    counts, the timeout invariant, and middle-daemon-kill recovery. task-13
    (fault x depth matrix) and task-15 (p2p multi-hop) reuse this seam.

Fixture handling (AC#5, task-3 deep-gate): we resolve the IMMUTABLE generation
(`readlink -f fixtures/out/current`), bind-mount ONLY its `cache/` subdir into
the origin - never the generation root, which holds the *.sec signing key. The
generation is immutable by contract and its manifest-sha is in its own name, so
no per-run copy is needed for pristine scenarios (the tree provably cannot
change under the container). Tamper/absent scenarios serve a scratch tree we
build from the cache with fixturelib - also key-free. `check-fixtures.py` (the
fail-closed gate) runs BEFORE anything is served (round-2 deep-gate finding).

Exit 0 iff every scenario's every oracle held; 1 if any failed; 2 on a
preflight/environment failure (nothing was proven).
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import fcntl
import json
import lzma
import os
import re
import shlex
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import types
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

import fixturelib as fx
from e2e_lan_custom import scenario_lan_custom, scenario_lan_custom_private_bootstrap
from e2e_substituter_errors import scenario_substituter_errors

# ---- constants -------------------------------------------------------------

# A label stamped on every pod/container/network we create, so cleanup can find and
# remove exactly our objects and nothing else on the host. The key marks the project
# (a blanket `--clean` filters on the key alone); the value names the RUN, so
# concurrent runs on one host (parallel CI jobs) never tear each other down.
# NIX_P2P_E2E_RUN_ID names the run and suffixes every pod/container/network name;
# unset is the single default run (label value "1", names without a suffix).
# Concurrent runs also need distinct NIX_P2P_E2E_HOST_PORT_BASE values (below).
LABEL_KEY = "nix-p2p-e2e"
RUN_ID = os.environ.get("NIX_P2P_E2E_RUN_ID", "")
if RUN_ID and (RUN_ID == "1" or not re.fullmatch(r"[A-Za-z0-9_.-]{1,24}", RUN_ID)):
    raise SystemExit(
        f"e2e: NIX_P2P_E2E_RUN_ID={RUN_ID!r} must be 1-24 of [A-Za-z0-9_.-] "
        "and not '1', the unset run's label value "
        "(it becomes part of podman object names and a label value)"
    )
PROJECT_LABEL = f"{LABEL_KEY}={RUN_ID or '1'}"
POD_PREFIX = f"{LABEL_KEY}-{RUN_ID}" if RUN_ID else LABEL_KEY
# The image is content-addressed (tagged by its store hash), so every run shares it.
IMAGE_REPO = "localhost/nix-p2p-e2e"

# In-pod ports (binary defaults, so the chain needs no reconfiguration).
ORIGIN_PORT = 8080
PROXY_PORT = 8081
DAEMON_PORT = 8082
# Host-published ports for host-side oracles (proxy admin, daemon cache-info).
# NIX_P2P_E2E_HOST_PORT_BASE moves all three (default 18080), e.g. on a host whose own
# deployed nix-p2p daemon already listens on 127.0.0.1:18082. A run uses
# base .. base + 1 + MAX_DAEMON_CHAIN, so concurrent runs need bases that far apart.
# Every port-publishing pod also carries PORTS_LABEL: the base is owned by one run at
# a time, so pods still carrying it at run start are a dead run's and hold our ports.
HOST_ORIGIN = int(os.environ.get("NIX_P2P_E2E_HOST_PORT_BASE", "18080"))
HOST_PROXY = HOST_ORIGIN + 1
HOST_DAEMON = HOST_ORIGIN + 2
PORTS_LABEL = f"{LABEL_KEY}.ports={HOST_ORIGIN}"
# Ceiling on `daemon_chain=N` (task-11): daemon i takes in-pod port DAEMON_PORT+i
# and host port HOST_DAEMON+i, so an unbounded N would eventually collide with
# other host services. Depth-3 is the standing test; 32 is a generous band
# (8082..8113 / 18082..18113) that fails fast on an absurd value.
MAX_DAEMON_CHAIN = 32

# Where a daemon's on-disk state (its narinfo disk cache) is mounted inside the
# container when a pod is given a `state_root`. The HOST side of that mount is
# what task-42 walks to measure disk footprint: host-side on purpose, because
# `du`/`find` are NOT in this image and an in-container probe would return
# rc=127 and pass unconditionally (the dead-oracle trap this repo has hit).
DAEMON_STATE_MOUNT = "/srv/state"

# The DoD honesty marker (Justfile `stub_marker`). A real harness with zero
# scenarios registered is a stub pretending to pass; we print this and fail
# closed if that ever happens, and `just e2e-scenario` succeeding proves it absent.
STUB_MARKER = "0 scenarios registered - NOT a pass"

# The four fixture payloads (task-3 workload v1); the closure `app -> lib`
# exercises signed References.
ALL_ATTRS = ("lib", "app", "zstd", "big")

# TASK-29: the narinfo-offload scenario's target set. A big-free subset (lib+app+
# zstd, all <=512 KiB) - narinfo is tiny, so the 110 MiB `big` payload adds cold-
# pull seconds without strengthening a narinfo-count oracle. `app` references `lib`,
# so the closure still exercises a dependency edge, not just leaf paths.
NARINFO_ATTRS = ("lib", "app", "zstd")

READY_TIMEOUT_S = 180.0
# Hang guards: how long the harness waits before calling something hung. They
# only turn a real hang into a RED; nothing asserts on them, so they are sized
# for a host running many e2e jobs at once, not for a quiet one.
# One admin/oracle HTTP exchange, or one raw socket read.
HTTP_HANG_GUARD_S = 60.0
# One readiness-poll attempt inside a loop bounded by READY_TIMEOUT_S.
PROBE_ATTEMPT_S = 10.0
# One client container run (a nix realise through the topology).
CLIENT_HANG_GUARD_S = 900.0

# --- libp2p (S7, TASK-161) ----------------------------------------------------
# The kad/identify network scope every libp2p node in an S7 pod shares (mismatched
# scopes give distinct kad protocol names, so the nodes never meet).
LIBP2P_SCOPE = "e2e-s7"
# Container mount for the TASK-103 public-NAR allowlist (a dedicated NON-world-writable
# writable dir; the store refuses a 0777 parent like /tmp). The host side is created 0755
# and rootless-podman maps it to container-root, satisfying the store's euid/ownership check.
LIBP2P_ALLOWLIST_MOUNT = "/var/lib/nix-p2p"
# Base TCP port for the in-pod libp2p listeners; role i (in `_daemon_roles` order)
# listens on LIBP2P_BASE_PORT + i. Deliberately far from the HTTP 808x band.
LIBP2P_BASE_PORT = 37000
# The operator admin (`--status-listen`) loopback port inside the consumer container (TASK-242).
# Loopback-only + queried via `podman exec` from inside the container (never host-published), so it
# only needs to avoid the in-container HTTP/libp2p bands above. Used by the containerized
# dependency-outage drill (`scenario_libp2p_bootstrap_outage`).
LIBP2P_STATUS_PORT = 39100
# A syntactically valid but UNREACHABLE ed25519 PeerId used as the GENESIS (BOOT)
# node's `--libp2p-bootstrap` entry. Every libp2p daemon requires a bootstrap peer, but
# the first node has no one to point at; kad's self-lookup against an unreachable entry
# fails best-effort (source_libp2p.rs), so the node still binds and joins as a lone kad
# router. Computed once from a fixed seed (identity-multihash of an ed25519 pubkey ->
# base58btc); it only needs to PARSE, never to answer. If a libp2p version bump ever
# rejects it, BOOT fails LOUD at CLI parse (not silently), so this cannot rot unnoticed.
LIBP2P_DUMMY_PEER = "12D3KooWPMRVzCGYHwfnPZAWzDX2A7YvyESXGYZx5WrBvc4vgsze"
# The dedicated BOOTSTRAP node's FIXED identity: a PURE kad router (NOT a provider, so
# it never announces and never hits the put-provider quorum a lone genesis provider
# cannot satisfy). Its identity seed is fixed so its PeerId is DERIVABLE offline - the
# provider and consumer bootstrap to `<LIBP2P_BOOT_PEER_ID>@/ip4/127.0.0.1/tcp/<port>`
# with no printed-address round-trip (a non-provider node cannot print its address).
# PeerId is the identity-multihash base58btc of the ed25519 pubkey of the seed; a drift
# between the two is caught at the first S7 run (P cannot reach BOOT -> announce fails).
LIBP2P_BOOT_SEED_HEX = "1b" * 32
LIBP2P_BOOT_PEER_ID = "12D3KooWBr7cTGxmMhdiGNcbesEusWMR1VG26jEQQgFr6wwZkNNf"
# Seconds to let the 3-node kad DHT converge (BOOT<->P<->C identify + routing) AFTER
# the consumer is up, BEFORE the measured build. A per-NAR `find_providers` that races
# an unconverged DHT would miss -> upstream fallback and a FALSE negative on the
# 0-egress oracle; this bounded settle makes the positive arm deterministic. Bounded
# (not a retry loop) so a genuinely broken discovery still fails the oracle, not hides.
LIBP2P_CONVERGE_S = 12.0
# TASK-282 AC#5 concurrency soak (coordinate TASK-14/247): a BOUNDED fleet size, single shot.
# 6 is a validated overlap point (the _CLIENT_SCRIPT barrier note observed full overlap at N=6)
# and is deliberately small: the box is SHARED, so this is a bounded de-flake / integrity-under-
# load probe, NEVER a stress farm. Clients synchronise on an explicit ready/go handshake rather
# than a fixed start delay; the per-client timeout bounds a hang into a RED (exit 124).
SOAK_N = 6
BARRIER_READY_MARKER = "BARRIER_READY"
SOAK_CLIENT_TIMEOUT_S = 900.0
# The separate-netns S7 (TASK-179) adds a routed inter-network hop (C on net-c ->
# podman host routing -> BOOT/P on net-p, SNAT'd), so give the DHT a slightly larger
# bounded settle than the shared-pod path. Still bounded (not a retry loop).
LIBP2P_NETNS_CONVERGE_S = 16.0
# TASK-257: mDNS query cadence + kad convergence on a fresh two-node LAN. mDNS emits its
# first query at startup, but discovery + routing-table population + a put/get round can take
# a little longer than the routed-bootstrap S7, so give the zero-bootstrap DHT a bit more.
LIBP2P_MDNS_CONVERGE_S = 22.0
# TASK-280 WIRE FREEZE: the FROZEN, versioned kad/nar/identify scope a `--profile lan-share` node
# derives (fabric-libp2p LAN_SHARE_NETWORK_SCOPE). A lan-share node is STRUCTURALLY not on the
# public `v1` DHT: this string, negotiated as the kad/nar protocol name, is the KEY-leg mitigation
# (AC#3) the isolation-bridge negative control below exercises. If this constant ever drifts from
# the Rust constant, the isolation-bridge scenario's lan-share pool would silently scope-isolate
# from itself (H could not reach P) -> its own positive control reddens, so a drift fails LOUD.
LIBP2P_LAN_SHARE_SCOPE = "lan-share.v1"
# The PUBLIC, un-scoped DEFAULT kad/nar scope a standard node derives when no `--profile lan-share`
# and no `--libp2p-scope` is given (fabric-libp2p; a bare consume-only leech resolves to exactly
# this — daemon-libp2p main.rs). Passed EXPLICITLY to the bridge X and the public leech P_pub in the
# isolation-bridge control to make "they are on the public v1 DHT, P is not" legible at the call site
# (explicit == the default, per the parity unit tests). Distinct from LIBP2P_SCOPE ("e2e-s7"), the
# arbitrary shared scope the OTHER libp2p scenarios pin their whole swarm to.
LIBP2P_DEFAULT_SCOPE = "v1"


class HarnessError(RuntimeError):
    """A raisable Pod-seam failure - replaces die()'s process-exit control flow.

    die() used to sys.exit(code). That is correct for the top-level scenario
    runner (`just e2e-scenario`) but wrong for the sweep INSTRUMENTS (profile_p2p,
    scale_sweep, sizeaxis): those must invalidate a single sweep POINT and record
    WHY, not abandon a multi-hour run. The old workaround caught SystemExit and
    sniffed `code == 2`, which LOST the message (only a stderr scrollback pointer)
    and demoted any argument error to a data-quality reason (TASK-60).

    Carries the human message via RuntimeError's args (so `str(err)` IS the
    message) plus the integer `code` die() would have exited with, so the
    top-level entry points reproduce the exact exit contract while the sweep
    instruments read the reason straight off the exception.
    """

    def __init__(self, message: str, code: int = 2) -> None:
        super().__init__(message)
        self.code = code


def die(message: str, code: int = 2) -> None:
    """Fail the Pod seam by RAISING HarnessError - it never returns.

    Deliberately does NOT print: printing is deferred to the boundaries. The
    top-level scenario/journey/measure runners translate HarnessError back to a
    single `e2e: FATAL` line + `sys.exit(code)` (so `just e2e-scenario` is unchanged); the
    sweep instruments catch it and record `str(err)` as the point's reason. A die
    that is caught-and-recorded therefore does not also spam stderr, and the
    message is never lost to a scrollback."""
    raise HarnessError(message, code)


# ---- podman plumbing -------------------------------------------------------


def podman() -> str:
    found = shutil.which("podman")
    if not found:
        die(
            "podman not found on PATH. The e2e harness needs rootless podman "
            "(host-verified: no Docker daemon). Install it or add it to the "
            "devshell; see task-5 notes."
        )
    return found


# Rootless podman refuses, rather than waits, when another podman process holds
# its state database: "database is locked". Many concurrent e2e runs on one
# podman hit that; the refused command did nothing, so it is retried.
PODMAN_DB_LOCKED = "database is locked"
PODMAN_LOCK_RETRIES = 10


def run(argv: list[str], *, check: bool = True, timeout: float | None = None):
    """Run a command, capturing output. Fails loudly with the stderr."""
    for attempt in range(PODMAN_LOCK_RETRIES + 1):
        result = subprocess.run(
            argv, capture_output=True, text=True, timeout=timeout, check=False
        )
        if result.returncode == 0 or PODMAN_DB_LOCKED not in result.stderr:
            break
        if attempt < PODMAN_LOCK_RETRIES:
            print(
                f"e2e: podman database locked, retrying: {' '.join(argv[1:4])}",
                file=sys.stderr,
                flush=True,
            )
            time.sleep(0.2 * (attempt + 1))
    if check and result.returncode != 0:
        die(
            f"command failed ({result.returncode}): {' '.join(argv)}\n"
            f"stdout: {result.stdout.strip()}\nstderr: {result.stderr.strip()}"
        )
    return result


def _address_plan_lock_path() -> Path:
    # Scoped like the conflict itself: one rootless podman instance per user, whose
    # runtime dir is XDG_RUNTIME_DIR (podman's own fallback without it is /tmp).
    runtime = os.environ.get("XDG_RUNTIME_DIR") or "/tmp"
    return Path(runtime) / f"nix-p2p-e2e-{os.getuid()}-address-plan.lock"


@contextlib.contextmanager
def address_plan_lock(pm: str, subnets: tuple[str, ...]):
    """Hold the host-wide lock on the e2e's FIXED podman subnets (the 10.211.x and
    203.0.113.0/24 address plans the multi-network topologies and their oracles are
    written against). Podman refuses a second network on a subnet already in use, so
    two concurrent runs of such a topology would collide; per-run names cannot help.

    Fixed-IP networks disable Podman DNS to avoid a shared port 53 dependency.
    Multicast DNS discovery runs in the daemon and remains enabled where tested.
    The lock is an flock, so the kernel releases it when its holder dies. Every network
    on these subnets is created and removed under it, hence any key-labelled network
    still on one of `subnets` once we hold the lock belongs to a run that died without
    tearing down: it is reclaimed (`network rm -f` also removes its containers)."""
    path = _address_plan_lock_path()
    with path.open("a") as handle:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print(
                f"e2e: another e2e run holds the podman address plan ({path}); waiting",
                flush=True,
            )
            fcntl.flock(handle, fcntl.LOCK_EX)
        listing = run(
            [
                pm,
                "network",
                "ls",
                "--filter",
                f"label={LABEL_KEY}",
                "--format",
                "{{.Name}} {{range .Subnets}}{{.Subnet}} {{end}}",
            ]
        ).stdout
        for line in listing.splitlines():
            name, *in_use = line.split()
            if set(in_use) & set(subnets):
                print(f"e2e: reclaiming stale network {name} on {in_use}", flush=True)
                run([pm, "network", "rm", "-f", name])
        yield


def busy_host_ports(ports: list[int]) -> list[int]:
    """The ports in `ports` that a listener on 127.0.0.1 still holds. SO_REUSEADDR
    as pasta binds them, so a TIME_WAIT leftover does not count as busy."""
    busy = []
    for port in ports:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", port))
            except OSError:
                busy.append(port)
    return busy


def await_host_ports_free(ports: list[int], deadline_s: float = 120.0) -> None:
    """Wait until this run's host ports are free before publishing them again.

    A pod still holding them (its removal failed, or is still finishing) would
    make pasta fail with "Failed to bind port ... Address already in use" and a
    generic libpod error. A port still busy at the deadline is held by something
    else: die naming the pods labelled with this base, so the holder is visible."""
    deadline = time.monotonic() + deadline_s
    busy = busy_host_ports(ports)
    while busy and time.monotonic() < deadline:
        time.sleep(0.1)
        busy = busy_host_ports(ports)
    if busy:
        holders = run(
            [
                podman(),
                "pod",
                "ps",
                "--filter",
                f"label={PORTS_LABEL}",
                "--format",
                "{{.Name}} {{.Status}}",
            ],
            check=False,
        ).stdout.strip()
        die(
            f"host ports {busy} (base {HOST_ORIGIN}) still in use after {deadline_s:.0f}s; "
            f"pods labelled with this base: {holders or 'none'}. Another process holds "
            "them: pick a different NIX_P2P_E2E_HOST_PORT_BASE or stop that process."
        )


def create_on_address_plan(topology) -> contextlib.ExitStack:
    """Run `topology._create()` holding the address-plan lock on `topology.SUBNETS`.
    Returns the stack whose close() runs `topology.stop()` and then unlocks, so the
    subnets stay locked until the networks are gone; on a raise it runs here."""
    with contextlib.ExitStack() as stack:
        stack.enter_context(address_plan_lock(topology._pm, topology.SUBNETS))
        stack.callback(topology.stop)
        topology._create()
        return stack.pop_all()


def _checked_proxy_stats(body: str | bytes) -> dict:
    """Incomplete history cannot support request-count and gap assertions."""
    stats = json.loads(body)
    if stats["dropped_records"] or stats["dropped_gaps"]:
        die(f"testproxy exceeded its observation budget: {stats}")
    return stats


def http_get(url: str, timeout: float = HTTP_HANG_GUARD_S) -> tuple[int, bytes]:
    """GET a URL, returning (status, body). A non-2xx is returned, not raised,
    because several oracles assert on the status itself (e.g. 404-fidelity)."""
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def http_post(url: str, timeout: float = HTTP_HANG_GUARD_S) -> tuple[int, bytes]:
    request = urllib.request.Request(url, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def daemon_reachable(timeout: float = HTTP_HANG_GUARD_S) -> bool:
    """True iff the daemon answers /nix-cache-info on its published host port.

    A killed (or never-started) daemon's forwarded port yields connection-
    refused - an OSError, which `urllib.error.URLError` subclasses - so this is
    the single 'is the daemon still there' probe shared by the s2 scenario and
    the J1 journey (task-6), rather than each re-implementing the try/except.
    """
    try:
        status, _ = http_get(f"http://127.0.0.1:{HOST_DAEMON}/nix-cache-info", timeout)
    except OSError:
        return False
    return status == 200


# ---- fixture + tamper trees ------------------------------------------------


@dataclass
class Fixtures:
    """The resolved immutable generation and its manifest."""

    generation: Path
    cache: Path  # generation/cache - the ONLY thing mounted into a container
    manifest: dict
    public_key: str

    def entry(self, attr: str) -> dict:
        for path in self.manifest["paths"]:
            if path["attr"] == attr:
                return path
        die(f"fixture manifest has no payload {attr!r}")
        raise AssertionError  # unreachable, satisfies type checkers

    def store_path(self, attr: str) -> str:
        return self.entry(attr)["store_path"]

    def nar_hash(self, attr: str) -> str:
        return self.entry(attr)["nar_hash"]


def resolve_fixtures(out_root: Path) -> Fixtures:
    generation = fx.resolve_current(out_root)
    if generation is None:
        die(
            f"no published fixture generation under {out_root}/current. Run "
            "`nix develop -c just fixtures-large` first."
        )
    manifest = json.loads((generation / "manifest.json").read_text())
    return Fixtures(
        generation=generation,
        cache=generation / "cache",
        manifest=manifest,
        public_key=manifest["public_key"],
    )


def _minimal_cache(fixtures: Fixtures, dst_cache: Path, attrs: list[str]) -> None:
    """Copy just the files needed to serve `attrs` into a fresh scratch cache.

    Mirrors check-fixtures.minimal_cache: keeps tamper scratch trees small and,
    crucially, key-free (no *.sec is ever copied - AC#5 holds by construction).
    """
    dst_cache.mkdir(parents=True)
    wanted = ["nix-cache-info"]
    for attr in attrs:
        entry = fixtures.entry(attr)
        wanted.append(fx.narinfo_name(entry["store_path"]))
        wanted.append(entry["url"])
    for relative in wanted:
        source = fixtures.cache / relative
        if not source.is_file():
            die(f"fixture is incomplete: {source} listed in manifest but absent")
        destination = dst_cache / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def _narinfo_path(cache: Path, fixtures: Fixtures, attr: str) -> Path:
    return cache / fx.narinfo_name(fixtures.store_path(attr))


def secret_key_problems(served_cache: Path) -> list[str]:
    """Every *.sec anywhere under the tree that will be bind-mounted into a
    container. Empty list == AC#5 holds. A module function so the mutation test
    (inject a .sec, expect non-empty) can exercise it without a running pod.
    """
    root = Path(served_cache)
    return sorted(str(p.relative_to(root)) for p in root.rglob("*.sec"))


def build_tamper_tree(fixtures: Fixtures, scratch: Path, kind: str) -> Path:
    """Build a key-free scratch cache serving a tampered `app` (refs `lib`).

    The three tampers are the fixturelib reference implementation (check-
    fixtures.py's bites), but here they are served to a real nix-DAEMON, which
    enforces require-sigs daemon-side and ignores the caller's keys - a
    different proof from check-fixtures' direct-store mode (task-3 SCOPE note).
    """
    cache = scratch / "cache"
    _minimal_cache(fixtures, cache, ["app", "lib"])
    target = _narinfo_path(cache, fixtures, "app")
    pairs = fx.parse_narinfo(target.read_text())

    if kind == "corrupt-sig":
        name, _, b64 = fx.field(pairs, "Sig").partition(":")
        flipped = ("B" if b64[0] != "B" else "C") + b64[1:]
        pairs = fx.replace_field(pairs, "Sig", f"{name}:{flipped}")
    elif kind == "foreign-key":
        _n, foreign_private, _s, _p = fx.keypair(
            fx.FOREIGN_SEED_PHRASE, fx.FOREIGN_KEY_NAME
        )
        pairs = fx.sign_narinfo(pairs, foreign_private, fx.FOREIGN_KEY_NAME)
    elif kind == "narhash":
        _n, private, _s, _p = fx.keypair()
        alg, _, digest = fx.field(pairs, "NarHash").partition(":")
        chars = list(digest)
        chars[25] = "z" if chars[25] != "z" else "y"
        pairs = fx.replace_field(pairs, "NarHash", f"{alg}:{''.join(chars)}")
        pairs = fx.sign_narinfo(pairs, private, fx.KEY_NAME)
    else:
        die(f"unknown tamper kind {kind!r}")

    target.write_text(fx.format_narinfo(pairs))
    return cache


@dataclass
class P2pSeed:
    """One raw NAR a libp2p provider seeds, plus the NarHash it backs. `filename`
    is the file's in-mount name (/srv/seed/<filename>); `nar_hash` is the full
    `sha256:<base32>` the narinfo carries; `nar_size` is the uncompressed byte
    length of the served NAR."""

    filename: str
    nar_hash: str
    nar_size: int
    store_path: str


def build_p2p_seed_dir(
    fixtures: Fixtures, scratch: Path, attrs: list[str]
) -> tuple[Path, list[P2pSeed]]:
    """Materialise the RAW (uncompressed) NAR for each `attr` into a fresh scratch
    dir a provider mounts and seeds. Already-raw NARs are copied; xz NARs are
    decompressed with stdlib `lzma` - so an `xz` fixture exercises the task-49
    compressed->raw narinfo rewrite while the provider still serves the raw bytes whose
    sha256 is the signed NarHash (Nix's gate 2 re-checks that on the client, so a
    wrong decompression fails LOUD rather than silently). zstd is unsupported here
    (no stdlib codec); pick raw/xz attrs.
    """
    seed_dir = scratch / "seed"
    seed_dir.mkdir(parents=True)
    seeds: list[P2pSeed] = []
    for attr in attrs:
        entry = fixtures.entry(attr)
        url = entry["url"]  # nar/<f>.nar[.xz|.zst]
        src = fixtures.cache / url
        nar_hash = entry["nar_hash"]  # sha256:<base32>
        digest = nar_hash.split(":", 1)[1]
        filename = f"{digest}.nar"
        dst = seed_dir / filename
        if url.endswith(".nar"):
            shutil.copy2(src, dst)
        elif url.endswith(".nar.xz"):
            dst.write_bytes(lzma.decompress(src.read_bytes()))
        else:
            die(f"build_p2p_seed_dir: no stdlib raw-NAR codec for {url!r} (use raw/xz)")
        actual = dst.stat().st_size
        if actual != entry["nar_size"]:
            die(
                f"raw NAR for {attr} is {actual} B but manifest NarSize is "
                f"{entry['nar_size']} B (decompression produced wrong bytes)"
            )
        seeds.append(
            P2pSeed(filename, nar_hash, entry["nar_size"], entry["store_path"])
        )
    return seed_dir, seeds


def private_scratch(tag: str) -> Path:
    """Atomically create a private run directory before creating writable mounts."""
    parent = os.environ.get("TMPDIR") or "/tmp"
    return Path(tempfile.mkdtemp(prefix=f"nix-p2p-{tag}-", dir=parent))


def libp2p_allowlist_volume(scratch: Path, tag: str) -> list[str]:
    """Create a PRIVATE (0755, NOT group/other-writable) host dir and return the podman
    `--volume` args mounting it writable at `LIBP2P_ALLOWLIST_MOUNT` for the provider's on-disk
    public-NAR allowlist (TASK-103). Rootless podman maps the host dir (owned by the runner) to
    container-root, so the store's euid-ownership + not-group/other-writable parent-dir checks
    both pass - unlike a shared 0777 /tmp, which the store rightly refuses as tamper-prone."""
    host_dir = (scratch / f"{tag}-allowlist").resolve()
    host_dir.mkdir(parents=True, exist_ok=True)
    host_dir.chmod(0o755)
    return ["--volume", f"{host_dir}:{LIBP2P_ALLOWLIST_MOUNT}"]


def build_corrupt_nar_tree(fixtures: Fixtures, scratch: Path) -> Path:
    """Build a key-free scratch cache serving `lib` with a PRISTINE, validly
    signed narinfo but a NAR whose content bytes are corrupted - so only the
    CONTENT-HASH gate can catch it (the signature still verifies).

    A byte is flipped DEEP in the payload region, not at offset 0. Flipping the
    archive magic (what testproxy's corrupt_nar fault does) makes nix fail with
    "input doesn't look like a Nix archive" - a NAR-PARSE error that proves
    nothing about the hash gate. `lib` is a 64 KiB uncompressed NAR, so a
    mid-file flip stays inside the file contents: the archive still parses and
    only the NarHash differs, yielding "hash mismatch importing path".
    """
    cache = scratch / "cache"
    _minimal_cache(fixtures, cache, ["lib"])
    nar = cache / fixtures.entry("lib")["url"]
    data = bytearray(nar.read_bytes())
    data[len(data) // 2] ^= 0xFF
    nar.write_bytes(bytes(data))
    return cache


# TASK-194 (191 AC#3): the STORE-supply provider's boot wrapper. It REALISES the real
# /nix/store path(s) into the provider's own store from the ORIGIN cache (require-sigs
# verified against the fixture key), asserts each is now a valid, dumpable store object,
# then `exec`s the daemon so the daemon becomes the container's main process (podman
# logs/kill still target it). The provider thus holds each path as UNPACKED FILES that nix
# manages - it never keeps a .nar at rest and regenerates the .nar on demand via
# `nix-store --dump` to serve peers. `set -euo pipefail` makes a failed realise or an
# un-dumpable path a LOUD abort BEFORE the daemon announces (never announce-then-decline).
_LIBP2P_PROVIDER_STORE_REALISE = r"""
set -euo pipefail
echo "STORE-SUPPLY: realising {store_paths} from {origin}"
nix-store --realise {store_paths} \
  --option substituters "{origin}" \
  --option trusted-public-keys "{key}" \
  --option require-sigs true \
  --option substitute true
for p in {store_paths}; do
  nix-store --dump "$p" >/dev/null
done
echo "STORE-SUPPLY: realised + dumpable; starting daemon"
exec {exec_cmd}
"""


# ---- the pod ---------------------------------------------------------------


def _canonical_narhash(value: str | None) -> str | None:
    """Normalise a NarHash to `sha256:<nix-base32>` (the manifest form).

    Accepts either that form (already canonical) or SRI `sha256-<base64>` as
    emitted by modern `nix path-info --json`. NarHash is sha256 of the NAR
    byte stream (`nix-store --dump`), so equality of the canonical value IS the
    bit-for-bit identity S1 requires.
    """
    if value is None:
        return None
    if ":" in value:  # already sha256:<nix-base32>
        return value
    if "-" in value:  # SRI: sha256-<base64>
        algo, _, b64 = value.partition("-")
        return f"{algo}:{fx.nix_base32(base64.b64decode(b64))}"
    return value


@dataclass
class ClientResult:
    exit_code: int
    stdout: str
    stderr: str
    path_info: dict = field(default_factory=dict)
    present: dict = field(default_factory=dict)
    valid: dict = field(default_factory=dict)

    def path_present(self, store_path: str) -> bool | None:
        """Whether `store_path` PHYSICALLY exists on the client container's store
        filesystem (`os.path.lexists` run in-container), INDEPENDENT of Nix
        registration. INFORMATIONAL only: stock Nix leaves a harmless UNREGISTERED
        residue at the target after a failed mid-body substitution, so this can be
        True even when the path is not servable - gate on `path_valid` instead.
        Returns None if the client script did not emit the marker."""
        value = self.present.get(store_path)
        return value if isinstance(value, bool) else None

    def path_valid(self, store_path: str) -> bool | None:
        """Whether Nix considers `store_path` a VALID, SERVABLE path in the client
        container (`nix-store --check-validity`). This is a REGISTRATION-VALIDITY
        predicate - INVALID (False) means Nix will not serve the path (an
        unregistered residue is not valid) - corroborated by `narhash`. It does
        NOT rehash the path's contents: byte-correctness is the positive arm's
        NarHash==signed oracle. True=valid, False=Nix reported the path not valid,
        None=unknown (the marker was absent or check-validity errored operationally
        rather than reporting the path invalid - callers gating on absence should
        treat None as fail-closed)."""
        value = self.valid.get(store_path)
        if value == "valid":
            return True
        if value == "invalid":
            return False
        return None

    def narhash(self, store_path: str) -> str | None:
        """NarHash for a realised path in the manifest's `sha256:<nix-base32>`
        form, or None. Modern `nix path-info --json` keys by store path and
        reports SRI `sha256-<base64>`; we canonicalise so the byte oracle can
        compare against the signed manifest hash regardless of nix's encoding.
        """
        info = self.path_info
        raw = None
        if isinstance(info, dict):
            entry = info.get(store_path)
            if isinstance(entry, dict):
                raw = entry.get("narHash")
            if raw is None:
                for value in info.values():
                    if isinstance(value, dict) and value.get("path") == store_path:
                        raw = value.get("narHash")
                        break
        elif isinstance(info, list):
            for value in info:
                if isinstance(value, dict) and value.get("path") == store_path:
                    raw = value.get("narHash")
                    break
        return _canonical_narhash(raw)


class Pod:
    """A running scenario topology in one rootless podman pod.

    origin (serves `served_cache` over HTTP) + testproxy + optionally daemon.
    Ports are published to the host so oracles run host-side. Use as a context
    manager so teardown is guaranteed even on an assertion failure.
    """

    def __init__(
        self,
        ctx: Ctx,
        name: str,
        served_cache: Path,
        with_daemon: bool,
        expect,
        daemon_extra_args: tuple[str, ...] = (),
        daemon_chain: int = 0,
        state_root: Path | None = None,
        libp2p_seed_dir: Path | None = None,
        libp2p_provider_seeds: tuple[P2pSeed, ...] = (),
        libp2p_trusted_key: str | None = None,
        libp2p_store_supply: bool = False,
        libp2p_announce_after_fetch: bool = False,
        libp2p_seed_and_grow: bool = False,
        libp2p_announce_budget: int = 256,
        libp2p_leech: bool = False,
        libp2p_consumer_status_port: int | None = None,
        proxy_write_idle_ms: int | None = None,
        daemon_binary: str = "/bin/daemon-libp2p",
    ):
        self.ctx = ctx
        self.pod = f"{POD_PREFIX}-{name}"
        self.served_cache = served_cache
        self.proxy_write_idle_ms = proxy_write_idle_ms
        # libp2p (S7, TASK-161): a THREE-daemon decentralized topology - a dedicated
        # BOOT node (a PURE kad router, FIXED identity, holds NO content and never
        # announces), a PROVIDER `P` that seeds the real target NAR and joins the DHT
        # through BOOT (so its put-provider reaches quorum against a reachable BOOT -
        # a lone genesis provider cannot), and a CONSUMER `C` wired to bootstrap off
        # BOOT ALONE - never told P's dial address. C discovers P via libp2p-kad
        # get_providers and resolves P's dial address via kad peer-routing (both inside
        # the fabric, TASK-159/169). Mutually exclusive with the plain
        # daemon/chain paths. All three share the pod's loopback netns (an HONEST scope
        # limit vs a separate-netns routed network - see `_create_libp2p`). BOOT (C's
        # only direct peer) holding NO content is what makes the F1 load-bearing
        # control clean: peer-served target bytes can ONLY have come from a
        # DHT-discovered+resolved dial to P.
        self.libp2p = bool(libp2p_provider_seeds)
        self.libp2p_seed_dir = libp2p_seed_dir
        self.libp2p_provider_seeds = tuple(libp2p_provider_seeds)
        # TASK-103: the trusted narinfo-signing key (the fixture cache key) the PROVIDER
        # must be handed so it can PROVE each seeded NAR public before announcing it over the
        # bootstrapped (public) DHT. When set, `_create_libp2p` opens a real public-NAR
        # allowlist on P, proves each seed's narinfo (mounted read-only under the seed dir)
        # public, and routes the announce through the allowlist gate - the LEGITIMATE
        # public-participation path that replaces the isolated-LAN refusal stopgap.
        self.libp2p_trusted_key = libp2p_trusted_key
        # TASK-194 (191 AC#3): STORE-supply provider mode. When True the provider does NOT
        # mount any .nar file; instead it REALISES the real /nix/store path(s) from the origin
        # cache at boot and serves each on demand via `nix-store --dump` (holding NO .nar at
        # rest), announced through the SAME verification-gated store path as the shipped daemon
        # (`--libp2p-provide-store`). `libp2p_seed_dir` then carries ONLY the signed narinfos
        # (mounted under /srv/seed/narinfos/) needed to prove each path public - never a .nar.
        self.libp2p_store_supply = bool(libp2p_store_supply)
        if self.libp2p_store_supply and not libp2p_trusted_key:
            die(
                "Pod: libp2p_store_supply requires libp2p_trusted_key (public-narinfo proof)"
            )
        # TASK-77 (announce-after-fetch): the provider `A` starts with NO static supply set +
        # `--libp2p-announce-after-fetch`. It holds nothing at boot; a scenario drives A's OWN
        # daemon to fetch the target from upstream (which materialises the path into A's store and
        # fires the announce), so a second consumer `B` can then discover A via kad and fetch from
        # it - the swarm GROWS. A learns the public allowlist DYNAMICALLY from the narinfo it
        # fetches (no `--libp2p-prove-public-narinfo` staging), so it still requires the trusted key.
        self.libp2p_announce_after_fetch = bool(libp2p_announce_after_fetch)
        # TASK-278 (ADDITIVE supply): the provider carries a STATIC `--libp2p-seed-nar` set
        # (`libp2p_provider_seeds`, served + announced at boot) AND `--libp2p-announce-after-fetch`
        # at the SAME time - the exact combo the pre-278 mode-select silently dropped. The scenario
        # drives A to ALSO self-fetch a DISTINCT path and grow, proving both legs live in one fabric.
        self.libp2p_seed_and_grow = bool(libp2p_seed_and_grow)
        self.libp2p_announce_budget = int(libp2p_announce_budget)
        # TASK-78 (leech / consume-only): the node in the PROVIDER slot `A` is instead launched as a
        # `--libp2p-leech` CONSUMER - it fetches the target through its own daemon (so it HOLDS the
        # path in its store) but its fabric is wrapped in a LeechFabric, so it SERVES nothing and
        # ANNOUNCES nothing. The second consumer `B` therefore finds NO provider record for the
        # target (A, the only holder, is a leech) and must fall back to upstream. This is the
        # peer-side proof that a leech gives nothing back; the mutation is running the SAME topology
        # with A as an announce-after-fetch provider (0 upstream on B instead of >=1). A leech needs
        # no trusted key / allowlist (it never announces), so those are not required here.
        self.libp2p_leech = bool(libp2p_leech)
        # TASK-242 item 3: when set, the CONSUMER runs with `--status-listen 127.0.0.1:<port>`,
        # so the containerized dependency-outage drill can read the LIVE `/nix-p2p/status` surface
        # from inside the consumer container (via `podman exec`) and watch bootstrap health flip when
        # BOOT is killed. `None` (every other scenario) runs the consumer with no admin surface.
        self.libp2p_consumer_status_port = (
            int(libp2p_consumer_status_port)
            if libp2p_consumer_status_port is not None
            else None
        )
        if self.libp2p_consumer_status_port is not None and not self.libp2p:
            die("Pod: libp2p_consumer_status_port requires a libp2p provider topology")
        if self.libp2p_leech and (
            self.libp2p_announce_after_fetch or self.libp2p_store_supply
        ):
            die(
                "Pod: libp2p_leech (consume-only) is mutually exclusive with the "
                "announce-after-fetch / store-supply provider modes"
            )
        if self.libp2p_announce_after_fetch and not libp2p_trusted_key:
            die(
                "Pod: libp2p_announce_after_fetch requires libp2p_trusted_key (the public-announce "
                "door proves each fetched path public via a trusted narinfo signature)"
            )
        if self.libp2p_seed_and_grow and not (
            self.libp2p_announce_after_fetch and self.libp2p_provider_seeds
        ):
            die(
                "Pod: libp2p_seed_and_grow (TASK-278 additive supply) requires "
                "libp2p_announce_after_fetch AND a non-empty libp2p_provider_seeds (the static seed "
                "set served + announced at boot alongside the growth hook)"
            )
        # Parsed once the provider announces; the positive oracle reads it to assert C
        # was NEVER configured with it (no-injection).
        self.libp2p_provider_identity: tuple[str, str] | None = None
        # The EXACT bootstrap entry (`<PeerId>@<multiaddr>`) the consumer is supposed to
        # be given - the real BOOT node and nothing else - recorded when the topology is
        # launched so the strengthened no-injection oracle can assert the consumer's
        # `--libp2p-bootstrap` set is EXACTLY this (no provider addr smuggled in as a
        # second bootstrap entry under a decoy PeerId).
        self.libp2p_boot_peer_entry: str | None = None
        # Every dial address the provider actually listens on (its configured
        # `--libp2p-listen` AND the address it announces/resolves to). The oracle asserts
        # NO consumer bootstrap entry resolves to any of these (out-of-band injection).
        self.libp2p_provider_listen_addrs: set[str] = set()
        if self.libp2p and (with_daemon or daemon_chain):
            die("Pod: libp2p is mutually exclusive with with_daemon/daemon_chain")
        # Optional HOST directory under which each daemon role gets its own
        # bind-mounted state dir (used as `--narinfo-cache-dir`). Present so
        # task-42 can measure a node's on-disk footprint by walking the host side
        # of the mount - the only observation point that needs no binary inside
        # the image. None means there is no host-persisted state mount; the daemon
        # may still keep pod-local state for the lifetime of its container.
        self.state_root = Path(state_root).resolve() if state_root else None
        # `daemon_chain=N` (task-11) runs N product daemons in series:
        # client -> daemon-1 -> ... -> daemon-N -> testproxy. It is mutually
        # exclusive with the single-daemon `with_daemon` path so the 15 existing
        # scenarios keep starting the daemon exactly as before (role "daemon"),
        # while chain scenarios opt in explicitly (roles "daemon-1".."daemon-N").
        self.daemon_chain = int(daemon_chain)
        if self.daemon_chain and with_daemon:
            die("Pod: pass either with_daemon or daemon_chain=N, not both")
        if self.daemon_chain < 0:
            die(f"Pod: daemon_chain must be >= 0, got {self.daemon_chain}")
        if self.daemon_chain > MAX_DAEMON_CHAIN:
            die(
                f"Pod: daemon_chain={self.daemon_chain} exceeds MAX_DAEMON_CHAIN "
                f"({MAX_DAEMON_CHAIN}); higher hop counts collide with other host ports"
            )
        self.with_daemon = with_daemon
        # Extra daemon CLI flags (task-9 product-side bite passes
        # --narinfo-cache-dir to toggle task-8's narinfo cache). Empty by default
        # so every existing scenario starts the daemon exactly as before.
        self.daemon_extra_args = tuple(daemon_extra_args)
        self.daemon_binary = daemon_binary
        self._pm = ctx.podman
        # Every pod that mounts a cache asserts AC#5, so the key-exclusion oracle
        # covers all 8 scenarios, not a hand-picked few.
        self._expect = expect

    def __enter__(self) -> Pod:
        self._assert_no_secret_key_served()
        self._create()
        return self

    def __exit__(self, *_exc) -> None:
        self.stop()

    def _c(self, role: str) -> str:
        return f"{self.pod}-{role}"

    def container(self, role: str) -> str:
        """The podman container name for `role`. Public because the task-18
        scale sweep resolves each node's HOST pid from it; reaching into `_c`
        from another module would make a private name load-bearing."""
        return self._c(role)

    def roles(self) -> list[str]:
        """Every long-lived role in this pod, in topology order. Clients are
        NOT here: they are ephemeral `--rm` containers, not pod members."""
        return ["origin", "proxy", *self._daemon_roles()]

    def daemon_roles(self) -> list[str]:
        """The product-daemon roles only (public view of `_daemon_roles`), so a
        resource sweep can tell a daemon apart from the fixture infrastructure
        it is measured against."""
        return self._daemon_roles()

    def host_pid(self, role: str) -> int:
        """The HOST pid of `role`'s init process (rootless podman runs it as our
        own uid, so /proc/<pid>/status and /proc/<pid>/fd are readable directly -
        no binary needs to exist inside the image, which is what killed an
        earlier in-container oracle that silently returned rc=127).

        FAIL-CLOSED: a missing or zero pid raises. 'Could not observe' must never
        be reportable as a resource sample."""
        result = run(
            [self._pm, "inspect", "-f", "{{.State.Pid}}", self._c(role)], check=False
        )
        raw = (result.stdout or "").strip()
        try:
            pid = int(raw)
        except ValueError:
            raise RuntimeError(
                f"host_pid({role!r}): podman inspect returned {raw!r} "
                f"(rc={result.returncode}, stderr={result.stderr.strip()!r})"
            ) from None
        if pid <= 0:
            raise RuntimeError(
                f"host_pid({role!r}): pid {pid} - the container is not running"
            )
        return pid

    def _daemon_roles(self) -> list[str]:
        """The daemon container roles this pod runs, in chain order (the FIRST
        is the chain head the client substitutes against). One "daemon" for the
        single-daemon path; "daemon-1".."daemon-N" for a `daemon_chain=N` pod."""
        if self.libp2p:
            # lp-consumer (index 0 -> DAEMON_PORT) is the client's substituter, so the
            # generic publish/await/HTTP loops map it to the standard daemon ports.
            # lp-provider (+1) holds the target NAR; lp-boot (+2) is the dedicated
            # bootstrap (a pure kad router, no content). Bring-up order (BOOT, then P,
            # then C) is handled in `_create_libp2p`; this list is the PORT/HTTP order.
            return ["lp-consumer", "lp-provider", "lp-boot"]
        if self.daemon_chain:
            return [f"daemon-{i}" for i in range(1, self.daemon_chain + 1)]
        if self.with_daemon:
            return ["daemon"]
        return []

    def daemon_host_port(self, index: int = 1) -> int:
        """Host-published port forwarding to daemon #index (1-based), for
        host-side oracles that time or probe a specific entry point. Entering
        the chain at daemon #i traverses (len(chain) - i + 1) hops, so daemon-1
        is the DEEPEST entry (full depth) and daemon-N is a single hop - the
        seam the timeout-invariant oracle uses to isolate the per-hop latency."""
        return HOST_DAEMON + (index - 1)

    def state_dir(self, role: str) -> Path:
        """HOST path backing `role`'s in-container state mount. Raises when the
        pod has no `state_root` - a caller asking for a footprint the pod was
        never configured to keep must fail loudly, not receive an empty dir that
        would measure as a comfortable 0 bytes."""
        if self.state_root is None:
            raise RuntimeError(
                f"state_dir({role!r}): this pod was created without state_root, "
                "so it has no on-disk state to measure (0 would be a lie)"
            )
        return self.state_root / role

    def _state_args(self, role: str) -> list[str]:
        """`podman run` fragments giving `role` its own host-backed state dir.

        Empty for a pod without `state_root`, so no daemon state is persisted or
        measured on the host. This does not make the daemon stateless inside its
        container."""
        if self.state_root is None:
            return []
        host_dir = self.state_dir(role)
        host_dir.mkdir(parents=True, exist_ok=True)
        return ["--volume", f"{host_dir}:{DAEMON_STATE_MOUNT}"]

    def _libp2p_allowlist_args(self) -> list[str]:
        """Podman `--volume` args mounting a private host dir for P's public-NAR allowlist
        (TASK-103). Delegates to the shared `libp2p_allowlist_volume` so the shared-pod and
        separate-netns topologies stage it identically."""
        return libp2p_allowlist_volume(self.ctx.scratch, self.pod)

    def _daemon_state_flags(self) -> list[str]:
        """Daemon CLI flags matching `_state_args`'s mount. Kept beside it so the
        mount and the flag that uses it cannot drift apart."""
        if self.state_root is None:
            return []
        return ["--narinfo-cache-dir", DAEMON_STATE_MOUNT]

    def _assert_no_secret_key_served(self) -> None:
        """AC#5, observed at the RIGHT boundary: walk the exact host tree that
        gets bind-mounted into the origin and assert no *.sec is under it.

        HOST-SIDE on purpose. The previous version shelled `find` INSIDE the
        container, but findutils is not in the image (buildEnv ships coreutils),
        so `podman exec ... find` returned rc=127 with empty stdout and the
        check passed unconditionally - a dead oracle that stayed green even with
        a real .sec injected into the served cache. We already hold the resolved
        host path (`served_cache`); walking it needs no container binary and
        observes precisely the bytes the origin will serve.
        """
        leaked = secret_key_problems(self.served_cache)
        self._expect(
            not leaked,
            "AC#5: no *.sec under the served cache tree (host-side walk)",
            f"leaked: {leaked}",
        )
        if leaked:
            # Trust invariant: a DETECTED secret must NEVER be mounted. Abort
            # before _create() rather than record-and-continue - the previous
            # version recorded the failing check but still called _create(), so
            # the injected key was bind-mounted and served at HTTP 200 (codex
            # re-gate finding). run_scenarios turns this raise into a failing
            # scenario; the key never enters a container.
            raise RuntimeError(
                f"AC#5 abort: secret key(s) {leaked} present in the served "
                "cache tree; refusing to mount"
            )
        # Meaningful only because the key really exists beside the cache: assert
        # that too, so this proves absence-FROM-THE-SERVED-TREE, not that no key
        # exists anywhere.
        gen_secrets = sorted(p.name for p in self.ctx.fixtures.generation.glob("*.sec"))
        self._expect(
            len(gen_secrets) >= 1,
            "AC#5 precondition: the signing key exists in the generation root",
            f"found {gen_secrets}",
        )

    def _create(self) -> None:
        # Remove a stale pod of the same name first (a previous crashed run).
        run([self._pm, "pod", "rm", "-f", "--ignore", self.pod], check=False)
        # Publish origin + proxy, plus one host port per daemon hop so a
        # per-entry-point oracle can probe any hop directly (host-side). The
        # single-daemon path publishes exactly 18082->8082 as before.
        publish = [
            "-p",
            f"127.0.0.1:{HOST_ORIGIN}:{ORIGIN_PORT}",
            "-p",
            f"127.0.0.1:{HOST_PROXY}:{PROXY_PORT}",
        ]
        for i, _role in enumerate(self._daemon_roles()):
            publish += ["-p", f"127.0.0.1:{HOST_DAEMON + i}:{DAEMON_PORT + i}"]
        await_host_ports_free(
            [HOST_ORIGIN, HOST_PROXY]
            + [HOST_DAEMON + i for i in range(len(self._daemon_roles()))]
        )
        run(
            [
                self._pm,
                "pod",
                "create",
                "--name",
                self.pod,
                "--label",
                PROJECT_LABEL,
                "--label",
                PORTS_LABEL,
                *publish,
            ]
        )
        # origin: static file server over the served cache (bind-mount, :ro).
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("origin"),
                "--label",
                PROJECT_LABEL,
                "--volume",
                f"{self.served_cache}:/srv/cache:ro",
                self.ctx.image,
                "python3",
                "-m",
                "http.server",
                str(ORIGIN_PORT),
                # 0.0.0.0, not loopback: rootless podman forwards a published
                # port to the container over a NON-loopback address, so a
                # loopback-only bind is unreachable from the host (host-verified).
                # Siblings still reach it on 127.0.0.1 - 0.0.0.0 covers loopback.
                "--bind",
                "0.0.0.0",
                "--directory",
                "/srv/cache",
            ]
        )
        # testproxy: caching proxy fronting origin; its request log is the oracle.
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("proxy"),
                "--label",
                PROJECT_LABEL,
                self.ctx.image,
                "/bin/testproxy",
                "--listen",
                f"0.0.0.0:{PROXY_PORT}",
                "--upstream",
                f"http://127.0.0.1:{ORIGIN_PORT}",
                "--cache-dir",
                "/tmp/proxy-cache",
                *(
                    ["--downstream-write-idle-ms", str(self.proxy_write_idle_ms)]
                    if self.proxy_write_idle_ms is not None
                    else []
                ),
            ]
        )
        # Daemons, in chain order. Each hop's upstream is the NEXT daemon in the
        # chain; the LAST hop's upstream is the testproxy. So the client enters
        # at daemon-1 and its request threads every daemon before reaching the
        # cache boundary (the only route from client to testproxy) - which is
        # exactly why the testproxy request count at depth-N proves the whole
        # chain carried the payload, no hop skipped.
        if self.libp2p:
            self._create_libp2p()
        else:
            roles = self._daemon_roles()
            for i, role in enumerate(roles):
                in_port = DAEMON_PORT + i
                if i + 1 < len(roles):
                    upstream = f"http://127.0.0.1:{DAEMON_PORT + i + 1}"
                else:
                    upstream = f"http://127.0.0.1:{PROXY_PORT}"
                run(
                    [
                        self._pm,
                        "run",
                        "-d",
                        "--pod",
                        self.pod,
                        "--name",
                        self._c(role),
                        "--label",
                        PROJECT_LABEL,
                        *self._state_args(role),
                        self.ctx.image,
                        self.daemon_binary,
                        "--listen",
                        f"0.0.0.0:{in_port}",
                        "--upstream",
                        upstream,
                        *self._daemon_state_flags(),
                        *self.daemon_extra_args,
                    ]
                )
        self._await_ready()

    def _create_libp2p(self) -> None:
        """Three-daemon decentralized libp2p bring-up (S7, TASK-161).

        Order matters: P (and C) must bootstrap to a REACHABLE BOOT, or P's
        put-provider announce cannot reach quorum (a lone genesis provider fails with
        "the quorum failed; needed 1 peers").

          1. BOOT: a PURE kad router - a consumer-shaped daemon (NOT a provider, so it
             never announces) with the FIXED LIBP2P_BOOT_SEED_HEX identity, so its
             PeerId (LIBP2P_BOOT_PEER_ID) is known offline without a printed-address
             round-trip. It requires a bootstrap peer like any libp2p daemon, so it
             points at LIBP2P_DUMMY_PEER (valid format, unreachable); its self-lookup
             fails best-effort and it still binds as a lone router. We wait for its HTTP
             readiness (a proxy for "kad listener bound") BEFORE starting P.
          2. P (provider): seeds the REAL target NAR, bootstraps to BOOT, joins the DHT
             and ANNOUNCES (quorum satisfied by the reachable BOOT). identify tells BOOT
             P's dial address - the address C later resolves via kad peer-routing. We
             read P's LIBP2P-PROVIDER-ADDR and stash it so the oracle can assert C was
             NEVER configured with it.
          3. C (consumer): bootstraps to BOOT ALONE. NO --libp2p-provider-addr. Its
             libp2p NarSource discovers P (get_providers) and resolves P's dial address
             (peer-routing) with zero injection.

        HONEST SCOPE (stated here, not discovered in the report): all three share the
        pod's loopback netns, so dial addresses are 127.0.0.1:<port>. This is NOT a
        separate-netns routed network; it proves the multi-PROCESS decentralized
        discover->resolve->fetch->serve path and the no-injection wiring, but it does
        not exercise NAT/routable-address handling, and it cannot fully isolate the
        peer-ROUTING (address-resolution) leg from an address an earlier kad query may
        have populated in the shared routing table (transport.rs's stated limit). The
        F1 load-bearing arm is discharged by BOOT holding NO content: peer-served target
        bytes can only have come from a DHT-mediated dial to P.
        """
        if self.libp2p_seed_dir is None:
            die("Pod: libp2p topology given seeds without libp2p_seed_dir")
        proxy = f"http://127.0.0.1:{PROXY_PORT}"
        boot_peer = f"{LIBP2P_BOOT_PEER_ID}@/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 2}"
        # SSOT for the no-injection oracle: the ONE bootstrap entry the consumer is
        # allowed to carry, and the provider's dial address it must never carry.
        self.libp2p_boot_peer_entry = boot_peer
        self.libp2p_provider_listen_addrs = {
            f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 1}"
        }

        # 1. BOOT: a pure kad router (fixed identity, no provider, no announce).
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("lp-boot"),
                "--label",
                PROJECT_LABEL,
                *self._state_args("lp-boot"),
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT + 2}",
                "--upstream",
                proxy,
                "--libp2p-listen",
                f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 2}",
                "--libp2p-bootstrap",
                f"{LIBP2P_DUMMY_PEER}@/ip4/127.0.0.1/tcp/1",
                # A kad SERVER that holds no content (the composite BOOT was a kad server;
                # a profile-less daemon-libp2p is a consume-only kad CLIENT, which cannot
                # satisfy a provider's put quorum).
                "--libp2p-router",
                "--libp2p-identity-seed",
                LIBP2P_BOOT_SEED_HEX,
                "--libp2p-scope",
                LIBP2P_SCOPE,
                *self._daemon_state_flags(),
            ]
        )
        # BOOT must be reachable before P announces; its HTTP readiness is our gate.
        self._await_http_ready("lp-boot", 2)

        # TASK-78: in LEECH mode the node in the provider slot `A` is a consume-only leech, launched
        # by a dedicated path that keeps the non-leech provider topology below byte-identical.
        if self.libp2p_leech:
            self._create_libp2p_leech(boot_peer, proxy)
            return

        # 2. P (provider): seeds the real target, bootstraps to BOOT, announces.
        seed_args: list[str] = []
        if self.libp2p_announce_after_fetch:
            # TASK-77: node A holds NOTHING at boot; it becomes a holder by FETCHING. It runs in
            # public-announce mode (trusted key + a writable allowlist file) but learns the
            # allowlist DYNAMICALLY from the narinfo it fetches, so NO `--libp2p-prove-public-narinfo`
            # staging and NO seed/provide-store args. The scenario drives A's own daemon to fetch.
            seed_args += [
                "--diagnostics",  # The growth oracle matches the exact published digest.
                "--libp2p-announce-after-fetch",
                "--libp2p-announce-budget",
                str(self.libp2p_announce_budget),
            ]
            # TASK-278 (ADDITIVE): ALSO carry the STATIC seed set at boot (served + announced) in the
            # SAME provider. The prove-public-narinfo staging for these seeds is added in the trusted-
            # key block below (guarded by libp2p_seed_and_grow), mirroring the static provider.
            if self.libp2p_seed_and_grow:
                for s in self.libp2p_provider_seeds:
                    seed_args += [
                        "--libp2p-seed-nar",
                        f"{s.nar_hash}=/srv/seed/{s.filename}",
                    ]
        elif self.libp2p_store_supply:
            # STORE-supply (TASK-194): serve the REAL realised /nix/store path via
            # `nix-store --dump` on demand - NO .nar mounted, nothing at rest. The narhash
            # binds the announce to the signed NarHash exactly as the seed path does.
            for s in self.libp2p_provider_seeds:
                seed_args += ["--libp2p-provide-store", f"{s.nar_hash}={s.store_path}"]
        else:
            for s in self.libp2p_provider_seeds:
                seed_args += [
                    "--libp2p-seed-nar",
                    f"{s.nar_hash}=/srv/seed/{s.filename}",
                ]
        # TASK-103 PUBLIC-announce door: hand P the trusted narinfo-signing key + an on-disk
        # allowlist, and PROVE each seeded NAR public through its signed narinfo. Only then does P
        # legitimately announce over the bootstrapped (public) DHT - the allowlist gate replaces
        # the isolated-LAN refusal. The allowlist lives on a DEDICATED writable mount (NOT /tmp:
        # the store refuses a world-writable parent dir, a real anti-tamper check); the host dir is
        # created 0755 and rootless-podman maps it to container-root, satisfying the euid check.
        allowlist_mount = (
            self._libp2p_allowlist_args() if self.libp2p_trusted_key else []
        )
        if self.libp2p_trusted_key:
            seed_args += [
                "--libp2p-trusted-public-key",
                self.libp2p_trusted_key,
                "--libp2p-public-allowlist-path",
                f"{LIBP2P_ALLOWLIST_MOUNT}/allowlist",
            ]
            # Announce-after-fetch (TASK-77) learns the allowlist from the narinfo it FETCHES at
            # runtime, so it stages NO prove-public-narinfo files for its GROWTH path; the static
            # providers do. TASK-278 (ADDITIVE): a seed-and-grow provider ALSO carries static seeds,
            # so those seeds' prove-public-narinfo files ARE staged (they announce at boot).
            if not self.libp2p_announce_after_fetch or self.libp2p_seed_and_grow:
                for s in self.libp2p_provider_seeds:
                    sh = libp2p_store_hash(s.store_path)
                    seed_args += [
                        "--libp2p-prove-public-narinfo",
                        f"{sh}=/srv/seed/narinfos/{sh}.narinfo",
                    ]
        # TASK-77: an announce-after-fetch node A fetches its content THROUGH ITS OWN DAEMON. If
        # that daemon's upstream were the testproxy, A's first fetch would WARM the proxy's NAR
        # cache, so a later consumer B could be served by the warm cache rather than by A - and the
        # kill-A control could no longer force an origin miss (the growth would be un-attributable).
        # So A's daemon fetches DIRECTLY from the ORIGIN (bypassing the proxy), keeping the proxy
        # cache COLD, exactly as the S8 store-supply provider realises from the origin. B's daemon
        # still fronts the proxy, so B's serve is cleanly attributable: 0 proxy egress <=> A served.
        provider_upstream = (
            f"http://127.0.0.1:{ORIGIN_PORT}"
            if self.libp2p_announce_after_fetch
            else proxy
        )
        daemon_argv = [
            "/bin/daemon-libp2p",
            "--listen",
            f"0.0.0.0:{DAEMON_PORT + 1}",
            "--upstream",
            provider_upstream,
            "--libp2p-provider",
            "--libp2p-listen",
            f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 1}",
            "--libp2p-bootstrap",
            boot_peer,
            "--libp2p-scope",
            LIBP2P_SCOPE,
            "--libp2p-print-peer-address",
            *seed_args,
            *self._daemon_state_flags(),
        ]
        # STORE-supply (TASK-194): before the daemon starts, REALISE the real store path(s)
        # into THIS provider's /nix/store from the ORIGIN (not the proxy - keeps the proxy's
        # NAR cache cold so the kill-P control below is a true upstream miss). Then `exec` the
        # daemon, which serves each path via `nix-store --dump` on demand and holds NO .nar.
        # Fail-loud: a failed realise or an un-dumpable path aborts before any announce.
        if self.libp2p_store_supply:
            store_paths = " ".join(
                shlex.quote(s.store_path) for s in self.libp2p_provider_seeds
            )
            realise_script = _LIBP2P_PROVIDER_STORE_REALISE.format(
                store_paths=store_paths,
                origin=f"http://127.0.0.1:{ORIGIN_PORT}",
                key=self.libp2p_trusted_key,
                exec_cmd=" ".join(shlex.quote(a) for a in daemon_argv),
            )
            container_cmd = ["bash", "-c", realise_script]
        else:
            container_cmd = daemon_argv
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("lp-provider"),
                "--label",
                PROJECT_LABEL,
                "--volume",
                f"{self.libp2p_seed_dir}:/srv/seed:ro",
                *allowlist_mount,
                *self._state_args("lp-provider"),
                self.ctx.image,
                *container_cmd,
            ]
        )
        # Announce-after-fetch node A prints NO seed/provide-store lines at boot (it holds nothing
        # yet), so await only its LIBP2P-PROVIDER-ADDR; a static provider awaits its N seed lines.
        n_startup_seeds = (
            0 if self.libp2p_announce_after_fetch else len(self.libp2p_provider_seeds)
        )
        prov_id, prov_listen = self._await_libp2p_identity(
            "lp-provider", n_startup_seeds
        )
        self.libp2p_provider_identity = (prov_id, prov_listen)
        # Fold the RESOLVED announce address in beside the configured one, so the oracle
        # rejects an injected bootstrap entry regardless of which form P's address took.
        self.libp2p_provider_listen_addrs.add(prov_listen)

        # 3. C (consumer): bootstraps to BOOT ALONE. NO provider-addr injection.
        # TASK-242: the dependency-outage drill adds a loopback --status-listen so it can read
        # live bootstrap health from inside the container.
        status_flags = (
            ["--status-listen", f"127.0.0.1:{self.libp2p_consumer_status_port}"]
            if self.libp2p_consumer_status_port is not None
            else []
        )
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("lp-consumer"),
                "--label",
                PROJECT_LABEL,
                *self._state_args("lp-consumer"),
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy,
                "--libp2p-listen",
                f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-bootstrap",
                boot_peer,
                "--libp2p-scope",
                LIBP2P_SCOPE,
                *status_flags,
                *self._daemon_state_flags(),
                *self.daemon_extra_args,
            ]
        )

    def _create_libp2p_leech(self, boot_peer: str, proxy: str) -> None:
        """TASK-78 leech topology: BOOT is already up. Launch A as a CONSUME-ONLY leech in the
        provider slot (port+1) and B as the second consumer (port+0, the client's substituter).

        A (leech): `--libp2p-leech`, bootstraps to BOOT, and fetches the target through its OWN
        daemon (ORIGIN-DIRECT upstream, so the proxy NAR cache stays COLD - B's later fallback is a
        true origin miss, not a warm-cache confound, exactly as the announce-after-fetch provider
        does). Its fabric is LeechFabric-wrapped, so it announces NOTHING and serves NOTHING: it
        never prints a provider identity, so this path awaits its HTTP readiness instead. A holds no
        content at boot; the scenario drives its fetch.

        B (consumer): identical to the non-leech consumer - bootstraps to BOOT ALONE, fronts the
        proxy. Because A (the only holder after it fetches) is a leech, B's `find_providers` MISSES
        and B falls back to upstream. The mutation (A as an announce-after-fetch provider) makes B's
        egress 0 instead.
        """
        # A leech never announces an identity/seed line, so there is nothing to await here and no
        # provider dial address to record for the no-injection oracle.
        self.libp2p_provider_identity = None
        origin = f"http://127.0.0.1:{ORIGIN_PORT}"

        # A: the leech in the provider slot (port+1). Origin-direct upstream keeps the proxy cold.
        # TASK-78 (fix): daemon-libp2p's --libp2p-leech wraps the fabric in peer_fabric::LeechFabric
        # and threads it into daemon_core::run - so this scenario exercises the CAPABILITY-SEAM mask
        # end to end.
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("lp-provider"),
                "--label",
                PROJECT_LABEL,
                *self._state_args("lp-provider"),
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT + 1}",
                "--upstream",
                origin,
                "--libp2p-leech",
                "--libp2p-listen",
                f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 1}",
                "--libp2p-bootstrap",
                boot_peer,
                "--libp2p-scope",
                LIBP2P_SCOPE,
                *self._daemon_state_flags(),
            ]
        )
        # The leech binds its libp2p listener before HTTP; a 200 here means it is a live swarm peer.
        self._await_http_ready("lp-provider", 1)

        # B: the second consumer (port+0), bootstraps to BOOT ALONE, fronts the proxy.
        run(
            [
                self._pm,
                "run",
                "-d",
                "--pod",
                self.pod,
                "--name",
                self._c("lp-consumer"),
                "--label",
                PROJECT_LABEL,
                *self._state_args("lp-consumer"),
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy,
                "--libp2p-listen",
                f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-bootstrap",
                boot_peer,
                "--libp2p-scope",
                LIBP2P_SCOPE,
                *self._daemon_state_flags(),
                *self.daemon_extra_args,
            ]
        )

    def _await_libp2p_identity(self, role: str, n_seeds: int) -> tuple[str, str]:
        """Poll `role`'s log for its LIBP2P-PROVIDER-ADDR + `n_seeds` LIBP2P-SEED lines.

        Returns (peer_id, dialable_multiaddr). Filters the announced listen addrs to a
        /ip4/127.0.0.1/ one (the in-pod loopback the harness dials) and strips any
        trailing /p2p/<id> component so the result is a bare multiaddr the daemon's
        `--libp2p-bootstrap <PeerId>@<multiaddr>` parser accepts. Fail-closed: dies if
        the node never announces within the readiness window (never wires a dead peer).
        """
        deadline = time.time() + READY_TIMEOUT_S
        # The captured value is a comma-separated multiaddr list the loopback filter below consumes.
        addr_re = re.compile(r"LIBP2P-PROVIDER-ADDR peer_id=(\S+) addrs=(\S+)")
        # Matches BOTH the seed-nar announce (`LIBP2P-SEED`) and the STORE-supply announce
        # (`LIBP2P-PROVIDE-STORE`, TASK-194), so identity-await works in either provider mode.
        seed_re = re.compile(r"LIBP2P-(?:SEED|PROVIDE-STORE) narhash=(\S+) ")
        while True:
            log = self.logs(role)
            addr = addr_re.search(log)
            seeds = seed_re.findall(log)
            if addr and len(seeds) >= n_seeds:
                peer_id, listen_csv = addr.group(1), addr.group(2)
                candidates = [
                    a for a in listen_csv.split(",") if a.startswith("/ip4/127.0.0.1/")
                ]
                candidates = candidates or listen_csv.split(",")
                addr_str = candidates[0]
                # Strip a trailing /p2p/<peerid> so the multiaddr is bare.
                if "/p2p/" in addr_str:
                    addr_str = addr_str.split("/p2p/", 1)[0]
                return peer_id, addr_str
            if time.time() > deadline:
                self._dump_logs()
                die(f"{role} never announced its libp2p identity + {n_seeds} seed(s)")
            time.sleep(0.25)

    def _await_http_ready(self, role: str, http_index: int) -> None:
        """Block until `role`'s HTTP daemon answers /nix-cache-info on its host port.

        Used to gate BOOT before the provider starts: the daemon binds its libp2p
        listener before it serves HTTP, so a 200 here means BOOT is dialable and P's
        announce can reach quorum against it. Fail-closed: dies if `role` never becomes
        ready (a provider that then fails announce would be the misleading symptom)."""
        url = f"http://127.0.0.1:{HOST_DAEMON + http_index}/nix-cache-info"
        deadline = time.time() + READY_TIMEOUT_S
        while True:
            try:
                status, _ = http_get(url, timeout=PROBE_ATTEMPT_S)
                if status == 200:
                    return
            except OSError:
                pass
            if time.time() > deadline:
                self._dump_logs()
                die(f"{role} did not become HTTP-ready at {url}")
            time.sleep(0.25)

    def libp2p_consumer_argv(self) -> list[str]:
        """The exact argv the consumer (`lp-consumer`) container was launched with,
        read back host-side via `podman inspect`. The no-injection oracle asserts the
        provider's PeerId and `--libp2p-provider-addr` are ABSENT from it, so a green
        S7 cannot be quietly explained by a hand-fed dial address."""
        result = run(
            [self._pm, "inspect", "-f", "{{json .Config.Cmd}}", self._c("lp-consumer")],
            check=False,
        )
        raw = (result.stdout or "").strip()
        try:
            argv = json.loads(raw)
        except json.JSONDecodeError:
            raise RuntimeError(
                f"libp2p_consumer_argv: podman inspect returned non-JSON {raw!r} "
                f"(rc={result.returncode}, stderr={result.stderr.strip()!r})"
            ) from None
        if not isinstance(argv, list):
            raise RuntimeError(f"libp2p_consumer_argv: expected a list, got {argv!r}")
        return [str(a) for a in argv]

    def _await_ready(self) -> None:
        targets = [
            (f"http://127.0.0.1:{HOST_ORIGIN}/nix-cache-info", "origin"),
            (f"http://127.0.0.1:{HOST_PROXY}/nix-cache-info", "testproxy"),
        ]
        for i, role in enumerate(self._daemon_roles()):
            targets.append((f"http://127.0.0.1:{HOST_DAEMON + i}/nix-cache-info", role))
        deadline = time.time() + READY_TIMEOUT_S
        for url, role in targets:
            while True:
                try:
                    status, _ = http_get(url, timeout=PROBE_ATTEMPT_S)
                    if status == 200:
                        break
                except OSError:
                    pass
                if time.time() > deadline:
                    self._dump_logs()
                    die(f"{role} did not become ready at {url}")
                time.sleep(0.25)

    def _dump_logs(self) -> None:
        for role in ["origin", "proxy", *self._daemon_roles()]:
            result = run([self._pm, "logs", self._c(role)], check=False)
            if result.stdout or result.stderr:
                print(f"--- logs {self._c(role)} ---", file=sys.stderr)
                print(result.stdout, result.stderr, file=sys.stderr)

    def stop(self) -> None:
        result = run([self._pm, "pod", "rm", "-f", "--ignore", self.pod], check=False)
        if result.returncode != 0:
            # Not raised: stop() runs on exit paths where a raise would mask the
            # scenario's own error. The next pod's port wait fails loudly if this
            # pod still holds the ports.
            print(
                f"e2e: WARNING pod rm {self.pod} failed ({result.returncode}): "
                f"{result.stderr.strip()}",
                file=sys.stderr,
                flush=True,
            )

    def kill(self, role: str) -> None:
        """Kill one role's container (task-7 crash-injection entry point).

        NOTE for task-7: to kill the daemon MID-NAR-transfer, start a
        `client_run` in the background (subprocess without wait), poll
        `proxy_stats()` until the NAR request appears, then call this. The
        truncated-transfer event is then visible in `proxy_log()`.
        """
        run([self._pm, "kill", self._c(role)], check=False)

    def logs(self, role: str) -> str:
        """The combined stdout+stderr a role's container has emitted, host-side
        via `podman logs`. task-6 (journey) reads the daemon's log to assert the
        operator-facing substitution story; task-7/9 reuse it for crash and
        counter narration. Returns "" for a role that never started."""
        result = run([self._pm, "logs", self._c(role)], check=False)
        return result.stdout + result.stderr

    # -- oracles (host-side) --

    def proxy_reset(self) -> None:
        status, _ = http_post(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/reset")
        if status != 200:
            die(f"proxy reset returned {status}")

    def proxy_stats(self) -> dict:
        status, body = http_get(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/stats")
        if status != 200:
            die(f"proxy stats returned {status}")
        return _checked_proxy_stats(body)

    def proxy_log(self) -> list[dict]:
        status, body = http_get(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/log")
        if status != 200:
            die(f"proxy log returned {status}")
        return json.loads(body)

    def proxy_in_flight(self) -> int:
        status, body = http_get(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/in-flight")
        if status != 200:
            die(f"proxy in-flight returned {status}")
        value = json.loads(body).get("in_flight")
        if isinstance(value, bool) or not isinstance(value, int) or value < 0:
            die(f"proxy in-flight returned invalid count: {body!r}")
        return value

    def proxy_faults(self, params: str) -> None:
        status, body = http_post(
            f"http://127.0.0.1:{HOST_PROXY}/__testproxy/faults?{params}"
        )
        if status != 200:
            die(f"proxy faults?{params} returned {status}: {body!r}")

    # -- client invocations (inside the pod netns) --

    def client_run(
        self,
        targets: list[str],
        substituters: str,
        keys: str,
        *,
        jobs: int = 1,
        conns: int = 1,
        start_at_ns: int = 0,
    ) -> ClientResult:
        """Substitute `targets` with a FRESH client (empty store + wiped
        narinfo cache, per the oracle-pairing rule) in single-user root nix.

        A fresh `podman run` container gives a clean /nix/store (image paths
        only, no fixtures) and an empty XDG cache, so counting is not made
        vacuous by a warm client. `jobs`/`conns` are max-substitution-jobs /
        http-connections; they DEFAULT to 1 because every counting scenario
        needs them pinned there (TESTING.md oracle-pairing rule). Only the
        task-18 scale sweep, which asserts no exact counts, moves them.
        `start_at_ns` is the concurrency barrier (0 = start immediately).
        """
        script = _format_client_script(
            subs=substituters,
            keys=keys,
            targets=targets,
            jobs=jobs,
            conns=conns,
            start_at_ns=start_at_ns,
        )
        result = run(
            [
                self._pm,
                "run",
                "--rm",
                "--pod",
                self.pod,
                "--label",
                PROJECT_LABEL,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(result)

    def client_daemon_run(
        self, target: str, substituters: str, sys_keys: str, caller_keys: str
    ) -> ClientResult:
        """Substitute `target` through a real nix-DAEMON as an UNTRUSTED user.

        This is the AC#3 enforcement path: the daemon (container root) enforces
        require-sigs and trusts only `sys_keys` from its own config; the client
        (uid 1000) passes `caller_keys`, which the daemon IGNORES. Same tampered
        inputs as check-fixtures, different enforcement point.
        """
        script = _CLIENT_DAEMON_SCRIPT.format(
            subs=substituters,
            sys_keys=sys_keys,
            caller_keys=caller_keys,
            target=target,
        )
        result = run(
            [
                self._pm,
                "run",
                "--rm",
                "--pod",
                self.pod,
                "--label",
                PROJECT_LABEL,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(result)

    def client_run_bg(
        self,
        targets: list[str],
        substituters: str,
        keys: str,
        *,
        jobs: int = 1,
        conns: int = 1,
        start_at_ns: int = 0,
        explicit_barrier: bool = False,
    ) -> BackgroundClient:
        """`client_run` started WITHOUT waiting, so N of them can be in flight at
        once (the task-18 concurrent-client sweep axis). Deliberately the SAME
        `_CLIENT_SCRIPT` as the synchronous path - a sweep that measured a
        different client script from the one the scenarios use would be
        measuring the harness, not the product. Distinct from
        `client_run_async`, which runs the crash-suite script (orphan scan,
        crash-specific option slot) and belongs to task-7.

        `start_at_ns` is a shared host epoch ns start instant; `explicit_barrier`
        instead synchronises clients on a ready/go stdin/stdout handshake (release
        via `release_explicit_barrier`) so overlap holds regardless of host load.
        The caller still VERIFIES overlap from REALISE_T0_NS/REALISE_T1_NS."""
        script = _format_client_script(
            subs=substituters,
            keys=keys,
            targets=targets,
            jobs=jobs,
            conns=conns,
            start_at_ns=start_at_ns,
            explicit_barrier=explicit_barrier,
        )
        cmd = [self._pm, "run", "--rm"]
        if explicit_barrier:
            cmd.append("-i")
        cmd.extend(
            [
                "--pod",
                self.pod,
                "--label",
                PROJECT_LABEL,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ]
        )
        popen = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE if explicit_barrier else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        return BackgroundClient(popen)

    def exec(self, role: str, argv: list[str], check: bool = False):
        return run([self._pm, "exec", self._c(role), *argv], check=check)

    def libp2p_consumer_status(self) -> str:
        """Read the LIVE operator `/nix-p2p/status` surface from INSIDE the consumer container
        (TASK-242 drill). Uses the SHIPPED admin-query client mode (`daemon-libp2p --status <addr>`)
        against the consumer's own loopback `--status-listen`, so the real client + surface path is
        exercised, not a hand-rolled GET. Returns the (already privacy-redacted) status body on
        success, or the client's stderr (an "ERR"/refusal) otherwise — the caller asserts on tokens.
        Requires the pod to have been built with `libp2p_consumer_status_port`."""
        if self.libp2p_consumer_status_port is None:
            die("libp2p_consumer_status: pod lacks libp2p_consumer_status_port")
        res = self.exec(
            "lp-consumer",
            [
                "/bin/daemon-libp2p",
                "--status",
                f"127.0.0.1:{self.libp2p_consumer_status_port}",
            ],
            check=False,
        )
        return res.stdout if res.stdout.strip() else res.stderr

    # -- crash-suite additions (task-7) --

    def client_run_async(
        self,
        targets: list[str],
        substituters: str,
        keys: str,
        *,
        extra_options: str = "",
        integrity: bool = False,
    ) -> BackgroundClient:
        """Start a `client_run` WITHOUT waiting, so the daemon can be killed or
        frozen mid-build (task-7). Same fresh-client discipline as `client_run`
        (clean store, wiped narinfo cache, max-substitution-jobs=1). `integrity`
        appends the post-crash store-integrity + orphan scan + verify/corrupt
        bite trailer (AC#3). Returns a handle whose `wait_result()` yields the
        same `ClientResult` a synchronous run would.
        """
        script = _CRASH_CLIENT_SCRIPT.format(
            subs=substituters,
            keys=keys,
            extra_opts=extra_options,
            targets=" ".join(targets),
        )
        if integrity:
            script += _INTEGRITY_TRAILER.format(targets=" ".join(targets))
        popen = subprocess.Popen(
            [
                self._pm,
                "run",
                "--rm",
                "--pod",
                self.pod,
                "--label",
                PROJECT_LABEL,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        return BackgroundClient(popen)

    def pause(self, role: str) -> None:
        """Freeze a role via the cgroup freezer (`podman pause`). This models a
        SIGSTOP stall: the process stops WITHOUT closing its sockets, so peers
        see no RST/FIN - the connection just goes silent (task-7 SIGSTOP case)."""
        run([self._pm, "pause", self._c(role)], check=False)

    def unpause(self, role: str) -> None:
        run([self._pm, "unpause", self._c(role)], check=False)

    def proxy_held_at(self) -> int | None:
        """Client bytes at which the armed `hold_nar_at_bytes` fault stopped a NAR
        stream, or None while nothing is held. Read over the proxy's host-published
        admin port, so it costs one loopback GET however loaded the host is."""
        status, body = http_get(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/held")
        if status != 200:
            die(f"proxy held returned {status}")
        value = json.loads(body).get("held_at")
        if value is not None and (
            isinstance(value, bool) or not isinstance(value, int)
        ):
            die(f"proxy held returned invalid offset: {body!r}")
        return value

    def proxy_held_narinfo(self) -> str | None:
        """Request path at which the armed `hold_narinfo` fault stopped a narinfo
        request, or None while nothing is held."""
        status, body = http_get(f"http://127.0.0.1:{HOST_PROXY}/__testproxy/held")
        if status != 200:
            die(f"proxy held returned {status}")
        value = json.loads(body).get("narinfo_held")
        if value is not None and not isinstance(value, str):
            die(f"proxy held returned invalid narinfo path: {body!r}")
        return value


class Libp2pNetnsTopology:
    """S7 SEPARATE-NETNS libp2p topology (TASK-179): the F1 discharge.

    Unlike the shared-loopback `Pod._create_libp2p` (all daemons in one pod netns),
    every daemon here runs as its OWN standalone `--network` container, so each has
    its OWN network namespace and therefore its OWN `127.0.0.1`. Consumer C sits on a
    DIFFERENT podman bridge network (`net-c`) from provider P / bootstrap BOOT /
    proxy / origin (`net-p`); rootless podman's host routing joins the two /24s (the
    e2e image ships NO iproute2, so there is no in-container `ip route` L3 router -
    inter-network reachability is podman's, verified by probe). The routed hop is
    real: C reaches P by P's ROUTABLE net-p IP, never a shared loopback.

    Separate loopbacks are exactly what let the address-RESOLUTION leg be isolated
    (the F1 caveat TASK-161 could not discharge on a shared pod netns). Two arms,
    a MINIMAL PAIR differing only in P's `--libp2p-listen`:

      * positive (`provider_loopback_only=False`): P listens on its routable net-p
        IP, so kad peer-routing resolves a DIALABLE address; C fetches from P; 0
        upstream NAR egress.
      * resolution-only-broken control (`provider_loopback_only=True`): P listens on
        `/ip4/127.0.0.1/tcp/<port>` ONLY. P is alive, announces the same content,
        and is reachable at its routable net-p IP (proven by an HTTP probe from
        INSIDE C's netns). But the address C RESOLVES for P via kad is `127.0.0.1`,
        which in C's own separate netns is C's empty loopback - the dial fails and C
        falls back to upstream (`upstream.nar>=1`). On a shared-loopback pod that
        very address would have reached P; here it cannot, so the peer-serve failure
        is attributable to RESOLUTION specifically - not to P being down, and not to
        an unroutable network path.
    """

    NET_C = f"{POD_PREFIX}-netns-c"
    NET_P = f"{POD_PREFIX}-netns-p"
    # Fixed /24s + IPs: `address_plan_lock` serialises them across concurrent runs
    # and reclaims a crashed run's network; the names are per run (POD_PREFIX).
    SUBNET_C = "10.211.31.0/24"
    SUBNET_P = "10.211.32.0/24"
    SUBNETS = (SUBNET_C, SUBNET_P)
    IP_CONSUMER = "10.211.31.10"
    IP_BOOT = "10.211.32.10"
    IP_PROVIDER = "10.211.32.11"
    IP_PROXY = "10.211.32.12"
    IP_ORIGIN = "10.211.32.13"

    def __init__(
        self,
        ctx: Ctx,
        name: str,
        served_cache: Path,
        seed_dir: Path,
        provider_seeds: tuple[P2pSeed, ...],
        expect,
        *,
        provider_loopback_only: bool = False,
        libp2p_trusted_key: str | None = None,
    ):
        self.ctx = ctx
        self._pm = ctx.podman
        self.prefix = f"{POD_PREFIX}-{name}"
        self.served_cache = served_cache
        self.seed_dir = seed_dir
        self.provider_seeds = tuple(provider_seeds)
        self._expect = expect
        self.provider_loopback_only = provider_loopback_only
        # TASK-103: the trusted narinfo-signing key so P can prove its seed public and announce
        # over the bootstrapped DHT through the allowlist gate (mirrors the shared-pod path).
        self.libp2p_trusted_key = libp2p_trusted_key
        self.provider_identity: tuple[str, str] | None = None

    def __enter__(self) -> "Libp2pNetnsTopology":
        # AC#5, observed at the boundary the origin serves (host-side walk), same
        # invariant every `Pod` asserts - a separate topology must not become a hole.
        leaked = secret_key_problems(self.served_cache)
        self._expect(
            not leaked,
            "AC#5 (netns): no *.sec under the served cache tree (host-side walk)",
            f"leaked: {leaked}",
        )
        if leaked:
            raise RuntimeError(f"AC#5 abort (netns): secret key(s) {leaked} present")
        self._held = create_on_address_plan(self)
        return self

    def __exit__(self, *_exc) -> None:
        self._held.close()

    def _c(self, role: str) -> str:
        return f"{self.prefix}-{role}"

    def roles(self) -> list[str]:
        return ["origin", "proxy", "lp-boot", "lp-provider", "lp-consumer"]

    def _create(self) -> None:
        pm = self._pm
        # Tear down any stragglers from a crashed prior run (containers BEFORE the
        # networks they attach to, or the network rm fails on an in-use network).
        for role in self.roles():
            run([pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        for net in (self.NET_C, self.NET_P):
            run([pm, "network", "rm", "-f", net], check=False)
        for subnet, net in ((self.SUBNET_C, self.NET_C), (self.SUBNET_P, self.NET_P)):
            run(
                [
                    pm,
                    "network",
                    "create",
                    "--label",
                    PROJECT_LABEL,
                    "--disable-dns",
                    "--subnet",
                    subnet,
                    net,
                ]
            )

        proxy_upstream = f"http://{self.IP_ORIGIN}:{ORIGIN_PORT}"
        proxy_url = f"http://{self.IP_PROXY}:{PROXY_PORT}"
        boot_peer = (
            f"{LIBP2P_BOOT_PEER_ID}@/ip4/{self.IP_BOOT}/tcp/{LIBP2P_BASE_PORT + 2}"
        )

        # origin: static file server over the served cache, on net-p.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("origin"),
                "--network",
                self.NET_P,
                "--ip",
                self.IP_ORIGIN,
                "--volume",
                f"{self.served_cache}:/srv/cache:ro",
                self.ctx.image,
                "python3",
                "-m",
                "http.server",
                str(ORIGIN_PORT),
                "--bind",
                "0.0.0.0",
                "--directory",
                "/srv/cache",
            ]
        )
        # testproxy: caching proxy fronting origin; its request log is the oracle.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("proxy"),
                "--network",
                self.NET_P,
                "--ip",
                self.IP_PROXY,
                self.ctx.image,
                "/bin/testproxy",
                "--listen",
                f"0.0.0.0:{PROXY_PORT}",
                "--upstream",
                proxy_upstream,
                "--cache-dir",
                "/tmp/proxy-cache",
            ]
        )
        # BOOT: a pure kad router (fixed identity, no provider, no announce), on net-p.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-boot"),
                "--network",
                self.NET_P,
                "--ip",
                self.IP_BOOT,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy_url,
                "--libp2p-listen",
                f"/ip4/{self.IP_BOOT}/tcp/{LIBP2P_BASE_PORT + 2}",
                "--libp2p-bootstrap",
                f"{LIBP2P_DUMMY_PEER}@/ip4/127.0.0.1/tcp/1",
                # A kad SERVER that holds no content (the composite BOOT was a kad server;
                # a profile-less daemon-libp2p is a consume-only kad CLIENT, which cannot
                # satisfy a provider's put quorum).
                "--libp2p-router",
                "--libp2p-identity-seed",
                LIBP2P_BOOT_SEED_HEX,
                "--libp2p-scope",
                LIBP2P_SCOPE,
            ]
        )
        self._await_http_ready("origin", self.IP_ORIGIN)
        self._await_http_ready("proxy", self.IP_PROXY)
        # BOOT must be dialable before P announces (a lone genesis provider cannot
        # reach put-provider quorum); HTTP readiness is the proxy for "kad bound".
        self._await_http_ready("lp-boot", self.IP_BOOT)

        # P (provider): seeds the target, bootstraps to BOOT, announces. The SINGLE
        # knob between the two arms: a routable listen (resolution SUCCEEDS) vs a
        # loopback-only listen (resolution yields a non-dialable address).
        prov_listen = (
            f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 1}"
            if self.provider_loopback_only
            else f"/ip4/{self.IP_PROVIDER}/tcp/{LIBP2P_BASE_PORT + 1}"
        )
        seed_args: list[str] = []
        for s in self.provider_seeds:
            seed_args += ["--libp2p-seed-nar", f"{s.nar_hash}=/srv/seed/{s.filename}"]
        # TASK-103 PUBLIC-announce door (mirrors Pod._create_libp2p): prove each seed public via
        # its signed narinfo (staged under /srv/seed/narinfos by _s7_seeds) before P announces.
        # The allowlist lives on a dedicated non-world-writable mount, not /tmp.
        allowlist_mount = (
            libp2p_allowlist_volume(self.ctx.scratch, self.prefix)
            if self.libp2p_trusted_key
            else []
        )
        if self.libp2p_trusted_key:
            seed_args += [
                "--libp2p-trusted-public-key",
                self.libp2p_trusted_key,
                "--libp2p-public-allowlist-path",
                f"{LIBP2P_ALLOWLIST_MOUNT}/allowlist",
            ]
            for s in self.provider_seeds:
                sh = libp2p_store_hash(s.store_path)
                seed_args += [
                    "--libp2p-prove-public-narinfo",
                    f"{sh}=/srv/seed/narinfos/{sh}.narinfo",
                ]
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-provider"),
                "--network",
                self.NET_P,
                "--ip",
                self.IP_PROVIDER,
                "--volume",
                f"{self.seed_dir}:/srv/seed:ro",
                *allowlist_mount,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy_url,
                "--libp2p-provider",
                "--libp2p-listen",
                prov_listen,
                "--libp2p-bootstrap",
                boot_peer,
                "--libp2p-scope",
                LIBP2P_SCOPE,
                "--libp2p-print-peer-address",
                *seed_args,
            ]
        )
        self.provider_identity = self._await_provider_identity(
            "lp-provider", len(self.provider_seeds)
        )
        # C (consumer): on net-c, bootstraps to BOOT ALONE (no --libp2p-provider-addr).
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-consumer"),
                "--network",
                self.NET_C,
                "--ip",
                self.IP_CONSUMER,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--diagnostics",  # Distinguish resolution failure from discovery miss.
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy_url,
                "--libp2p-listen",
                f"/ip4/{self.IP_CONSUMER}/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-bootstrap",
                boot_peer,
                "--libp2p-scope",
                LIBP2P_SCOPE,
            ]
        )
        self._await_http_ready("lp-consumer", self.IP_CONSUMER, network=self.NET_C)

    def _exec_get(self, container: str, url: str, timeout: float = HTTP_HANG_GUARD_S):
        """HTTP GET `url` from INSIDE `container`'s netns via python3 (the image has
        no curl). Returns (status:int|None, body:str). status None = the request
        never completed (connection refused / timeout / unreachable)."""
        py = (
            "import sys,urllib.request\n"
            "try:\n"
            f"    r=urllib.request.urlopen('{url}',timeout={timeout})\n"
            "    sys.stdout.write(str(r.status)+'\\n'+r.read().decode('utf-8','replace'))\n"
            "except Exception as e:\n"
            "    sys.stdout.write('ERR '+type(e).__name__+' '+str(e))\n"
        )
        res = run([self._pm, "exec", container, "python3", "-c", py], check=False)
        out = res.stdout or ""
        first, _, rest = out.partition("\n")
        try:
            return int(first.strip()), rest
        except ValueError:
            return None, out

    def _post(self, container: str, url: str, timeout: float = HTTP_HANG_GUARD_S):
        py = (
            "import sys,urllib.request\n"
            f"req=urllib.request.Request('{url}',method='POST',data=b'')\n"
            f"r=urllib.request.urlopen(req,timeout={timeout})\n"
            "sys.stdout.write(str(r.status))\n"
        )
        res = run([self._pm, "exec", container, "python3", "-c", py], check=False)
        try:
            return int((res.stdout or "").strip())
        except ValueError:
            return None

    def _await_http_ready(self, role: str, ip: str, network: str | None = None) -> None:
        """Block until `role`'s HTTP daemon answers /nix-cache-info. Probed from a
        throwaway container ON THE SAME network as `role` (default net-p) - the
        container's port is not host-published, so the probe runs in-network."""
        net = network or self.NET_P
        url = f"http://{ip}:{ORIGIN_PORT if role == 'origin' else PROXY_PORT if role == 'proxy' else DAEMON_PORT}/nix-cache-info"
        deadline = time.time() + READY_TIMEOUT_S
        while True:
            res = run(
                [
                    self._pm,
                    "run",
                    "--rm",
                    "--label",
                    PROJECT_LABEL,
                    "--network",
                    net,
                    self.ctx.image,
                    "python3",
                    "-c",
                    f"import urllib.request;print(urllib.request.urlopen('{url}',timeout={PROBE_ATTEMPT_S:.0f}).status)",
                ],
                check=False,
            )
            if (res.stdout or "").strip() == "200":
                return
            if time.time() > deadline:
                self._dump_logs()
                die(f"netns {role} did not become HTTP-ready at {url}")
            time.sleep(0.4)

    def _await_provider_identity(self, role: str, n_seeds: int) -> tuple[str, str]:
        """Poll `role`'s log for LIBP2P-PROVIDER-ADDR + `n_seeds` LIBP2P-SEED lines;
        return (peer_id, announced_listen_csv). Fail-closed: dies if it never
        announces (never wires a dead peer)."""
        deadline = time.time() + READY_TIMEOUT_S
        # The captured value is a comma-separated multiaddr list the loopback filter below consumes.
        addr_re = re.compile(r"LIBP2P-PROVIDER-ADDR peer_id=(\S+) addrs=(\S+)")
        # Matches BOTH the seed-nar announce (`LIBP2P-SEED`) and the STORE-supply announce
        # (`LIBP2P-PROVIDE-STORE`, TASK-194), so identity-await works in either provider mode.
        seed_re = re.compile(r"LIBP2P-(?:SEED|PROVIDE-STORE) narhash=(\S+) ")
        while True:
            log = self.logs(role)
            addr = addr_re.search(log)
            seeds = seed_re.findall(log)
            if addr and len(seeds) >= n_seeds:
                return addr.group(1), addr.group(2)
            if time.time() > deadline:
                self._dump_logs()
                die(
                    f"netns {role} never announced its libp2p identity + {n_seeds} seed(s)"
                )
            time.sleep(0.25)

    def logs(self, role: str) -> str:
        res = run([self._pm, "logs", self._c(role)], check=False)
        return res.stdout + res.stderr

    def _dump_logs(self) -> None:
        for role in self.roles():
            res = run([self._pm, "logs", self._c(role)], check=False)
            if res.stdout or res.stderr:
                print(f"--- logs {self._c(role)} ---", file=sys.stderr)
                print(res.stdout, res.stderr, file=sys.stderr)

    def consumer_argv(self) -> list[str]:
        """The exact argv `lp-consumer` was launched with (the no-injection oracle)."""
        res = run(
            [self._pm, "inspect", "-f", "{{json .Config.Cmd}}", self._c("lp-consumer")],
            check=False,
        )
        raw = (res.stdout or "").strip()
        try:
            argv = json.loads(raw)
        except json.JSONDecodeError:
            raise RuntimeError(f"consumer_argv: non-JSON {raw!r}") from None
        return [str(a) for a in argv]

    def proxy_reset(self) -> None:
        status = self._post(
            self._c("proxy"), f"http://127.0.0.1:{PROXY_PORT}/__testproxy/reset"
        )
        if status != 200:
            die(f"netns proxy reset returned {status}")

    def proxy_stats(self) -> dict:
        status, body = self._exec_get(
            self._c("proxy"), f"http://127.0.0.1:{PROXY_PORT}/__testproxy/stats"
        )
        if status != 200:
            die(f"netns proxy stats returned {status}: {body!r}")
        return _checked_proxy_stats(body)

    def provider_reachable_from_consumer(self) -> tuple[int | None, str]:
        """Prove, FROM INSIDE C's netns, that P is alive and its routable net-p IP is
        reachable - an HTTP GET of P's /nix-cache-info at its ROUTABLE address. This
        is the control arm's load-bearing evidence: the peer-serve failed while P was
        up and the path existed, so RESOLUTION (not liveness/reachability) is what
        broke."""
        return self._exec_get(
            self._c("lp-consumer"),
            f"http://{self.IP_PROVIDER}:{DAEMON_PORT}/nix-cache-info",
        )

    def client_run(self, targets: list[str], keys: str) -> "ClientResult":
        """Realise `targets` with a FRESH client on net-c, substituting ONLY from C's
        daemon (at C's routable net-c IP). Same `_CLIENT_SCRIPT` + `_parse_client` the
        pod path uses, so the byte oracle is identical."""
        subs = f"http://{self.IP_CONSUMER}:{DAEMON_PORT}?priority=10"
        script = _format_client_script(subs=subs, keys=keys, targets=targets)
        res = run(
            [
                self._pm,
                "run",
                "--rm",
                "--label",
                PROJECT_LABEL,
                "--network",
                self.NET_C,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(res)

    def kill(self, role: str) -> None:
        run([self._pm, "kill", self._c(role)], check=False)

    def stop(self) -> None:
        for role in self.roles():
            run([self._pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        for net in (self.NET_C, self.NET_P):
            run([self._pm, "network", "rm", "-f", net], check=False)


class Libp2pMdnsTopology:
    """TASK-257 mDNS bootstrap topology: the ZERO-BOOTSTRAP LAN proof.

    Every daemon runs as its OWN `--network` container (own netns, own 127.0.0.1) but ALL
    share ONE podman bridge network (a single multicast-capable L2 segment), because mDNS is
    link-local MULTICAST and would NOT cross the isolated per-role netns the routed S7 uses.
    NO node is EVER given `--libp2p-bootstrap`: a same-scope neighbour is discovered purely
    over mDNS, its ADDRESS is fed into kad's routing/bootstrap path (`add_address`), and the
    consumer then discovers WHO holds the content via kad get_providers and fetches it. The
    ONLY way any node learns a peer's address is mDNS - proven by the no-injection argv
    oracle (no bootstrap, no provider-addr) AND by the mutation the caller runs (different
    `--libp2p-scope` => the scoped kad protocol refuses the join => upstream fallback).

    Consumers are launched with `--libp2p-leech` (honest consume-only). daemon-libp2p runs
    consume-only as a kad CLIENT, so a leech cannot store the provider's put-record: with only
    leeches beside it, a lone provider fails its put-quorum and exits (TASK-331; the retired
    composite ran leeches as kad servers). `quorum_router=True` adds a content-less
    `--libp2p-router` (a kad SERVER that serves and announces nothing) in the provider's scope,
    itself found only via mDNS, so the topology stays zero-bootstrap and no node can serve the
    target except the provider.
    """

    SUBNET = "10.211.33.0/24"
    SUBNETS = (SUBNET,)
    IP_ORIGIN = "10.211.33.13"
    IP_PROXY = "10.211.33.12"
    IP_PROVIDER = "10.211.33.11"
    # Consumer-like roles get their own IPs; the provider always discovers them via mDNS.
    ROLE_IPS = {"lp-consumer": "10.211.33.10", "lp-helper": "10.211.33.14"}
    IP_ROUTER = "10.211.33.15"

    def __init__(
        self,
        ctx: Ctx,
        name: str,
        served_cache: Path,
        seed_dir: Path,
        provider_seeds: tuple[P2pSeed, ...],
        expect,
        *,
        provider_scope: str,
        # role -> scope for each consumer-like daemon (a leech that fetches). Same scope as
        # the provider => it can resolve; a different scope => scope isolation must block it.
        consumers: tuple[tuple[str, str], ...],
        libp2p_trusted_key: str,
        # TASK-273 (discovery-only): roles that run the PRIMARY /bin/daemon-libp2p binary as a
        # `--profile lan-share` node whose DISCOVERY is implicit from the profile (NO --libp2p-mdns,
        # NO --libp2p-bootstrap, NO --libp2p-scope — mDNS is the profile default; that is the real
        # teeth). SUPPLY + a listen are passed EXPLICITLY (--libp2p-provider, a loopback
        # --libp2p-listen, --libp2p-announce-after-fetch) because the AC#5 auto-defaults were
        # reverted to TASK-278 — a bare lan-share fails loud on missing supply/listen. Its `scope` in
        # `consumers` is IGNORED (a zeroconfig node carries NO --libp2p-scope; it derives the FROZEN
        # `lan-share.v1` from the profile, so the caller must set the whole pool to lan-share.v1).
        zeroconfig_roles: tuple[str, ...] = (),
        # TASK-283: extra environment passed into the DAEMON containers only (never origin/proxy).
        # The discovery-latency scenario sets {"RUST_LOG": "info"} so daemon-libp2p's
        # `init_tracing()` (TASK-272) installs its stderr subscriber and the fabric-libp2p
        # `DISCOVERY-LATENCY-*` markers surface in `podman logs`. Empty by default so every OTHER
        # scenario sharing this topology stays byte-for-byte unchanged (no subscriber installed).
        daemon_env: dict[str, str] | None = None,
        # TASK-331: start a content-less kad-server router in the provider's scope (mDNS-only,
        # no bootstrap) as the lone provider's put-quorum peer. Needed whenever every other
        # same-scope node is a consume-only leech (a kad client).
        quorum_router: bool = False,
    ):
        self.ctx = ctx
        self.quorum_router = quorum_router
        self._pm = ctx.podman
        self.daemon_env = dict(daemon_env or {})
        self.prefix = f"{POD_PREFIX}-{name}"
        self.served_cache = served_cache
        self.seed_dir = seed_dir
        self.provider_seeds = tuple(provider_seeds)
        self._expect = expect
        self.provider_scope = provider_scope
        self.consumers = tuple(consumers)
        self.libp2p_trusted_key = libp2p_trusted_key
        self.zeroconfig_roles = frozenset(zeroconfig_roles)
        self.provider_identity: tuple[str, str] | None = None
        self.NET = f"{self.prefix}-net"

    def __enter__(self) -> "Libp2pMdnsTopology":
        leaked = secret_key_problems(self.served_cache)
        self._expect(
            not leaked,
            "AC#5 (mdns): no *.sec under the served cache tree (host-side walk)",
            f"leaked: {leaked}",
        )
        if leaked:
            raise RuntimeError(f"AC#5 abort (mdns): secret key(s) {leaked} present")
        self._held = create_on_address_plan(self)
        return self

    def __exit__(self, *_exc) -> None:
        self._held.close()

    def _c(self, role: str) -> str:
        return f"{self.prefix}-{role}"

    def _env_args(self) -> list[str]:
        """`podman run` `-e KEY=VALUE` fragments for the daemon containers (TASK-283). Sorted so
        the argv is deterministic (stable across runs); empty when no daemon_env was requested."""
        args: list[str] = []
        for k, v in sorted(self.daemon_env.items()):
            args += ["-e", f"{k}={v}"]
        return args

    def roles(self) -> list[str]:
        router = ["lp-router"] if self.quorum_router else []
        return [
            "origin",
            "proxy",
            *router,
            "lp-provider",
            *[r for r, _ in self.consumers],
        ]

    def _create(self) -> None:
        pm = self._pm
        for role in self.roles():
            run([pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        run([pm, "network", "rm", "-f", self.NET], check=False)
        # A dedicated bridge = ONE multicast-capable L2 segment all nodes share.
        run(
            [
                pm,
                "network",
                "create",
                "--label",
                PROJECT_LABEL,
                "--disable-dns",
                "--subnet",
                self.SUBNET,
                self.NET,
            ]
        )

        proxy_url = f"http://{self.IP_PROXY}:{PROXY_PORT}"
        # origin: static file server over the served cache.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("origin"),
                "--network",
                self.NET,
                "--ip",
                self.IP_ORIGIN,
                "--volume",
                f"{self.served_cache}:/srv/cache:ro",
                self.ctx.image,
                "python3",
                "-m",
                "http.server",
                str(ORIGIN_PORT),
                "--bind",
                "0.0.0.0",
                "--directory",
                "/srv/cache",
            ]
        )
        # testproxy: caching proxy fronting origin; its request log is the egress oracle.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("proxy"),
                "--network",
                self.NET,
                "--ip",
                self.IP_PROXY,
                self.ctx.image,
                "/bin/testproxy",
                "--listen",
                f"0.0.0.0:{PROXY_PORT}",
                "--upstream",
                f"http://{self.IP_ORIGIN}:{ORIGIN_PORT}",
                "--cache-dir",
                "/tmp/proxy-cache",
            ]
        )
        self._await_http_ready("origin", self.IP_ORIGIN)
        self._await_http_ready("proxy", self.IP_PROXY)

        # CONSUMERS FIRST: they come up mDNS-live so that when the provider announces (a lone
        # genesis provider needs a put-quorum peer), a same-scope consumer is already
        # discoverable. NO --libp2p-bootstrap on ANY of them - mDNS is the only entry path.
        for role, scope in self.consumers:
            ip = self.ROLE_IPS[role]
            if role in self.zeroconfig_roles:
                # TASK-273 DISCOVERY-ONLY TEETH: mDNS is IMPLICIT from `--profile lan-share` (the node
                # carries NO --libp2p-mdns, NO --libp2p-bootstrap, NO --libp2p-scope). SUPPLY + a
                # listen are the operator's EXPLICIT choice (the AC#5 auto-defaults were reverted to
                # TASK-278), so this DISCOVERY-ONLY node pins a loopback --libp2p-listen and an
                # explicit give side (--libp2p-provider + --libp2p-announce-after-fetch as its
                # grows-from-fetch supply; the provider flag is required because the
                # announce-after-fetch companion check runs before the --profile back-fill). The
                # load-bearing bit under test here is that DISCOVERY (mDNS) is defaulted by the profile
                # alone. (TASK-276 later relaxed the guard to ALSO admit an EXPLICIT private-LAN
                # --libp2p-listen for SERVING cross-host — proven separately by the
                # libp2p-lan-share-cross-host-serve scenario; this scenario keeps loopback because its
                # subject is B's DISCOVERY, not its reachability.) Runs the PRIMARY /bin/daemon-libp2p.
                argv = [
                    "/bin/daemon-libp2p",
                    "--listen",
                    f"0.0.0.0:{DAEMON_PORT}",
                    "--upstream",
                    proxy_url,
                    "--profile",
                    "lan-share",
                    "--libp2p-provider",
                    "--libp2p-listen",
                    "/ip4/127.0.0.1/tcp/0",
                    "--libp2p-announce-after-fetch",
                ]
                run(
                    [
                        pm,
                        "run",
                        "-d",
                        "--label",
                        PROJECT_LABEL,
                        "--name",
                        self._c(role),
                        "--network",
                        self.NET,
                        "--ip",
                        ip,
                        *self._env_args(),
                        self.ctx.image,
                        *argv,
                    ]
                )
                # A lone-genesis lan-share provider waits (bounded) for a same-scope mDNS peer before
                # it binds its HTTP listener, so allow the same generous window the provider gets.
                self._await_http_ready(role, ip, timeout=READY_TIMEOUT_S + 45.0)
            else:
                run(
                    [
                        pm,
                        "run",
                        "-d",
                        "--label",
                        PROJECT_LABEL,
                        "--name",
                        self._c(role),
                        "--network",
                        self.NET,
                        "--ip",
                        ip,
                        *self._env_args(),
                        self.ctx.image,
                        "/bin/daemon-libp2p",
                        "--listen",
                        f"0.0.0.0:{DAEMON_PORT}",
                        "--upstream",
                        proxy_url,
                        "--libp2p-leech",
                        "--libp2p-mdns",
                        "--libp2p-listen",
                        f"/ip4/{ip}/tcp/{LIBP2P_BASE_PORT}",
                        "--libp2p-scope",
                        scope,
                    ]
                )
                self._await_http_ready(role, ip)

        if self.quorum_router:
            # The provider's put-quorum peer: a kad SERVER holding no content (TASK-331), on the
            # provider's scope, mDNS-live before the provider announces. NO bootstrap.
            run(
                [
                    pm,
                    "run",
                    "-d",
                    "--label",
                    PROJECT_LABEL,
                    "--name",
                    self._c("lp-router"),
                    "--network",
                    self.NET,
                    "--ip",
                    self.IP_ROUTER,
                    *self._env_args(),
                    self.ctx.image,
                    "/bin/daemon-libp2p",
                    "--listen",
                    f"0.0.0.0:{DAEMON_PORT}",
                    "--upstream",
                    proxy_url,
                    "--libp2p-router",
                    "--libp2p-mdns",
                    "--libp2p-listen",
                    f"/ip4/{self.IP_ROUTER}/tcp/{LIBP2P_BASE_PORT}",
                    "--libp2p-scope",
                    self.provider_scope,
                ]
            )
            self._await_http_ready("lp-router", self.IP_ROUTER)

        # PROVIDER LAST: same-scope, seeds the target, proves each seed public through the
        # trusted-key allowlist door, announces over the mDNS-formed DHT. NO bootstrap. A DURABLE
        # --libp2p-state-dir pins its identity across restarts, which is what makes the put-quorum
        # RETRY below safe: the allowlist file's MAC is keyed by the identity seed, so a restart
        # under a fresh identity would fail to reopen its own allowlist - the durable seed keeps the
        # PeerId (and thus the MAC key) stable so a retried announce reopens the SAME allowlist.
        allowlist_mount = libp2p_allowlist_volume(self.ctx.scratch, self.prefix)
        state_host = self.ctx.scratch / f"{self.prefix}-provider-state"
        state_host.mkdir(parents=True, exist_ok=True)
        seed_args: list[str] = []
        for s in self.provider_seeds:
            seed_args += ["--libp2p-seed-nar", f"{s.nar_hash}=/srv/seed/{s.filename}"]
        seed_args += [
            "--libp2p-trusted-public-key",
            self.libp2p_trusted_key,
            "--libp2p-public-allowlist-path",
            f"{LIBP2P_ALLOWLIST_MOUNT}/allowlist",
            "--libp2p-state-dir",
            "/srv/state",
        ]
        for s in self.provider_seeds:
            sh = libp2p_store_hash(s.store_path)
            seed_args += [
                "--libp2p-prove-public-narinfo",
                f"{sh}=/srv/seed/narinfos/{sh}.narinfo",
            ]
        provider_argv = [
            "run",
            "-d",
            "--label",
            PROJECT_LABEL,
            "--name",
            self._c("lp-provider"),
            "--network",
            self.NET,
            "--ip",
            self.IP_PROVIDER,
            "--volume",
            f"{self.seed_dir}:/srv/seed:ro",
            "--volume",
            f"{state_host}:/srv/state",
            *allowlist_mount,
            *self._env_args(),
            self.ctx.image,
            "/bin/daemon-libp2p",
            "--listen",
            f"0.0.0.0:{DAEMON_PORT}",
            "--upstream",
            proxy_url,
            "--libp2p-provider",
            "--libp2p-mdns",
            "--libp2p-listen",
            f"/ip4/{self.IP_PROVIDER}/tcp/{LIBP2P_BASE_PORT + 1}",
            "--libp2p-scope",
            self.provider_scope,
            "--libp2p-print-peer-address",
            *seed_args,
        ]
        run([pm, *provider_argv])
        # TASK-257 F-4: NO external restart. A lone-genesis provider (zero-bootstrap / mDNS) can
        # lose the startup put-quorum race, but the daemon now RETRIES the announce IN-PROCESS
        # within a bounded window (ANNOUNCE_QUORUM_RETRY_WINDOW_SECS), waiting for a same-scope LAN
        # peer to join via mDNS - so the process STAYS ALIVE and announces without any supervisor
        # restart. We simply await the identity within a window that covers that in-daemon retry.
        # If it never announces, the feature is broken (a lone provider stayed undiscoverable) and
        # this fails LOUD - it is NOT papered over by a restart.
        ident = self._await_provider_identity_no_restart(
            "lp-provider", len(self.provider_seeds), READY_TIMEOUT_S + 45.0
        )
        self.provider_identity = ident

    def _await_http_ready(
        self, role: str, ip: str, timeout: float = READY_TIMEOUT_S
    ) -> None:
        port = (
            ORIGIN_PORT
            if role == "origin"
            else PROXY_PORT
            if role == "proxy"
            else DAEMON_PORT
        )
        url = f"http://{ip}:{port}/nix-cache-info"
        deadline = time.time() + timeout
        while True:
            res = run(
                [
                    self._pm,
                    "run",
                    "--rm",
                    "--label",
                    PROJECT_LABEL,
                    "--network",
                    self.NET,
                    self.ctx.image,
                    "python3",
                    "-c",
                    f"import urllib.request;print(urllib.request.urlopen('{url}',timeout={PROBE_ATTEMPT_S:.0f}).status)",
                ],
                check=False,
            )
            if (res.stdout or "").strip() == "200":
                return
            if time.time() > deadline:
                self._dump_logs()
                die(f"mdns {role} did not become HTTP-ready at {url}")
            time.sleep(0.4)

    def _await_provider_identity_no_restart(
        self, role: str, n_seeds: int, window_s: float
    ):
        """Poll for LIBP2P-PROVIDER-ADDR + n_seeds seed announce lines (printed only AFTER a
        successful announce), WITHOUT ever restarting the provider (TASK-257 F-4). The daemon's
        in-process bounded announce retry keeps the process alive while a same-scope LAN peer joins
        via mDNS, so the announce lands with no external supervisor. Dies LOUD if the provider
        exits (announce hard-failed) or never announces within `window_s`."""
        deadline = time.time() + window_s
        addr_re = re.compile(r"LIBP2P-PROVIDER-ADDR peer_id=(\S+) addrs=(\S+)")
        seed_re = re.compile(r"LIBP2P-(?:SEED|PROVIDE-STORE) narhash=(\S+) ")
        while time.time() < deadline:
            log = self.logs(role)
            addr = addr_re.search(log)
            seeds = seed_re.findall(log)
            if addr and len(seeds) >= n_seeds:
                return addr.group(1), addr.group(2)
            state = run(
                [self._pm, "inspect", "-f", "{{.State.Status}}", self._c(role)],
                check=False,
            ).stdout.strip()
            if state == "exited":
                self._dump_logs()
                die(
                    f"mdns provider ({role}) EXITED without announcing - the in-daemon announce "
                    "retry did not land a lone-genesis announce (feature broken; NOT restarting)"
                )
            time.sleep(0.3)
        self._dump_logs()
        die(
            f"mdns provider ({role}) never announced within {window_s:.0f}s (no restart, F-4)"
        )

    def logs(self, role: str) -> str:
        res = run([self._pm, "logs", self._c(role)], check=False)
        return res.stdout + res.stderr

    def _dump_logs(self) -> None:
        for role in self.roles():
            res = run([self._pm, "logs", self._c(role)], check=False)
            if res.stdout or res.stderr:
                print(f"--- logs {self._c(role)} ---", file=sys.stderr)
                print(res.stdout, res.stderr, file=sys.stderr)

    def consumer_argv(self, role: str = "lp-consumer") -> list[str]:
        res = run(
            [self._pm, "inspect", "-f", "{{json .Config.Cmd}}", self._c(role)],
            check=False,
        )
        raw = (res.stdout or "").strip()
        try:
            argv = json.loads(raw)
        except json.JSONDecodeError:
            raise RuntimeError(f"consumer_argv: non-JSON {raw!r}") from None
        return [str(a) for a in argv]

    def provider_reachable_from(self, role: str) -> tuple[int | None, str]:
        """From INSIDE `role`'s netns, GET the provider's /nix-cache-info at its routable IP -
        proves the provider is ALIVE and the L2 path exists, so a fallback isolates SCOPE, not
        liveness."""
        py = (
            "import sys,urllib.request\n"
            f"try:\n    r=urllib.request.urlopen('http://{self.IP_PROVIDER}:{DAEMON_PORT}/nix-cache-info',timeout={PROBE_ATTEMPT_S:.0f})\n"
            "    sys.stdout.write(str(r.status))\n"
            "except Exception as e:\n    sys.stdout.write('ERR '+type(e).__name__)\n"
        )
        res = run([self._pm, "exec", self._c(role), "python3", "-c", py], check=False)
        out = (res.stdout or "").strip()
        try:
            return int(out), out
        except ValueError:
            return None, out

    def proxy_reset(self) -> None:
        status = self._post(
            self._c("proxy"), f"http://127.0.0.1:{PROXY_PORT}/__testproxy/reset"
        )
        if status != 200:
            die(f"mdns proxy reset returned {status}")

    def _post(self, container: str, url: str):
        py = (
            "import sys,urllib.request\n"
            f"req=urllib.request.Request('{url}',method='POST',data=b'')\n"
            f"sys.stdout.write(str(urllib.request.urlopen(req,timeout={HTTP_HANG_GUARD_S:.0f}).status))\n"
        )
        res = run([self._pm, "exec", container, "python3", "-c", py], check=False)
        try:
            return int((res.stdout or "").strip())
        except ValueError:
            return None

    def proxy_stats(self) -> dict:
        py = (
            "import sys,urllib.request\n"
            f"sys.stdout.write(urllib.request.urlopen('http://127.0.0.1:{PROXY_PORT}/__testproxy/stats',timeout={HTTP_HANG_GUARD_S:.0f}).read().decode())\n"
        )
        res = run(
            [self._pm, "exec", self._c("proxy"), "python3", "-c", py], check=False
        )
        return _checked_proxy_stats(res.stdout)

    def client_run(self, role: str, targets: list[str], keys: str) -> "ClientResult":
        """Realise `targets` with a FRESH client substituting ONLY from `role`'s daemon (its
        routable IP), the SAME `_CLIENT_SCRIPT`/`_parse_client` the pod path uses."""
        ip = self.ROLE_IPS[role]
        subs = f"http://{ip}:{DAEMON_PORT}?priority=10"
        script = _format_client_script(subs=subs, keys=keys, targets=targets)
        res = run(
            [
                self._pm,
                "run",
                "--rm",
                "--label",
                PROJECT_LABEL,
                "--network",
                self.NET,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(res)

    def stop(self) -> None:
        for role in self.roles():
            run([self._pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        run([self._pm, "network", "rm", "-f", self.NET], check=False)


class Libp2pLanShareServeTopology:
    """TASK-276 AC#4: two `--profile lan-share` daemon-libp2p nodes on ONE multicast bridge, each on
    a DISTINCT private container IP, prove CROSS-HOST SERVING (not merely discovery).

    Node A (server) is a lan-share that SEEDS the target and binds an EXPLICIT provably-private
    --libp2p-listen on its container IP (TASK-276 FIX #B dropped the interface auto-resolve — the
    operator names the LAN address; the guard ADMITS a provably-private listen). It emits the SERVING
    disclosure BEFORE the serve gate activates (FIX #3). Node B (consumer) is a lan-share that
    discovers A purely over profile-default mDNS and peer-fetches the target FROM A cross-host.

    The upstream.nar==0 oracle BITES on the relax: with the OLD guard a lan-share could bind only
    loopback, so B (a separate container/netns) could never dial A and would fall back to upstream.
    NEITHER node carries --libp2p-bootstrap / --libp2p-provider-addr / --libp2p-scope / allowlist:
    mDNS is the sole entry path and the no-allowlist LAN door (AdmitAllPublication) admits the seed. B
    is A's same-scope put-quorum peer on the daemon default scope "v1", so the 2-node genesis announce
    lands (both run kad in SERVER mode as provider profiles).
    """

    SUBNET = "10.211.34.0/24"
    SUBNETS = (SUBNET,)
    IP_ORIGIN = "10.211.34.13"
    IP_PROXY = "10.211.34.12"
    IP_A = "10.211.34.11"  # server: bare lan-share, seeds, AC#2 auto-resolves this IP
    IP_B = "10.211.34.10"  # consumer: bare lan-share, announce-after-fetch, AC#2 auto-resolves

    def __init__(
        self,
        ctx,
        name,
        served_cache,
        seed_dir,
        provider_seeds,
        expect,
        warm_target=None,
    ):
        self.ctx = ctx
        self._pm = ctx.podman
        self.prefix = f"{POD_PREFIX}-{name}"
        self.served_cache = served_cache
        self.seed_dir = seed_dir
        self.provider_seeds = tuple(provider_seeds)
        # None (default): A SEEDS the target (--libp2p-seed-nar). Set: A serves its STORE
        # instead - no seeds, --libp2p-announce-after-fetch, and the scenario warms A's
        # store with this path before B fetches (the plain store-serving lan-share leg).
        self.warm_target = warm_target
        self._expect = expect
        self.NET = f"{self.prefix}-net"
        self.server_identity = None

    def __enter__(self):
        leaked = secret_key_problems(self.served_cache)
        self._expect(
            not leaked,
            "AC#5 (lan-serve): no *.sec under the served cache tree (host-side walk)",
            f"leaked: {leaked}",
        )
        if leaked:
            raise RuntimeError(
                f"AC#5 abort (lan-serve): secret key(s) {leaked} present"
            )
        self._held = create_on_address_plan(self)
        return self

    def __exit__(self, *_exc):
        self._held.close()

    def _c(self, role):
        return f"{self.prefix}-{role}"

    def roles(self):
        return ["origin", "proxy", "lp-server", "lp-consumer"]

    def _create(self):
        pm = self._pm
        for role in self.roles():
            run([pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        run([pm, "network", "rm", "-f", self.NET], check=False)
        run(
            [
                pm,
                "network",
                "create",
                "--label",
                PROJECT_LABEL,
                "--disable-dns",
                "--subnet",
                self.SUBNET,
                self.NET,
            ]
        )

        proxy_url = f"http://{self.IP_PROXY}:{PROXY_PORT}"
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("origin"),
                "--network",
                self.NET,
                "--ip",
                self.IP_ORIGIN,
                "--volume",
                f"{self.served_cache}:/srv/cache:ro",
                self.ctx.image,
                "python3",
                "-m",
                "http.server",
                str(ORIGIN_PORT),
                "--bind",
                "0.0.0.0",
                "--directory",
                "/srv/cache",
            ]
        )
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("proxy"),
                "--network",
                self.NET,
                "--ip",
                self.IP_PROXY,
                self.ctx.image,
                "/bin/testproxy",
                "--listen",
                f"0.0.0.0:{PROXY_PORT}",
                "--upstream",
                f"http://{self.IP_ORIGIN}:{ORIGIN_PORT}",
                "--cache-dir",
                "/tmp/proxy-cache",
            ]
        )
        self._await_http_ready("origin", self.IP_ORIGIN)
        self._await_http_ready("proxy", self.IP_PROXY)

        # CONSUMER B FIRST so it is mDNS-live as A's put-quorum peer when A announces. lan-share with
        # an EXPLICIT private-LAN --libp2p-listen on its container IP (TASK-276 FIX #B removed the
        # auto-resolve — the operator names the LAN address; the guard ADMITS a provably-private
        # listen). NO --libp2p-mdns/bootstrap/scope (mDNS is the profile default). announce-after-fetch
        # is its grow-from-fetch SUPPLY (a lan-share is always a provider and needs some supply).
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-consumer"),
                "--network",
                self.NET,
                "--ip",
                self.IP_B,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy_url,
                "--profile",
                "lan-share",
                "--libp2p-provider",
                "--libp2p-announce-after-fetch",
                "--libp2p-listen",
                f"/ip4/{self.IP_B}/tcp/0",
            ]
        )
        self._await_http_ready("lp-consumer", self.IP_B, timeout=READY_TIMEOUT_S + 45.0)

        # SERVER A: a lan-share that either SEEDS the target (--libp2p-seed-nar) or SERVES ITS
        # STORE (warm_target: no seeds, --libp2p-announce-after-fetch; the scenario then
        # realises the target in A's own container so it lands in A's /nix/store), with an
        # EXPLICIT private-LAN --libp2p-listen on its container IP (10.211.34.11); the guard
        # ADMITS it (RFC1918) and serves cross-host. NO allowlist / prove-public-narinfo:
        # the isolated-LAN door admits the supply (same-pin public nixpkgs; the consumer
        # independently re-verifies the NAR against the upstream-signed narinfo).
        seed_args = []
        for s in self.provider_seeds:
            seed_args += ["--libp2p-seed-nar", f"{s.nar_hash}=/srv/seed/{s.filename}"]
        warm_args = (
            [
                "--libp2p-announce-after-fetch",
                "--lan-upstream-public-key",
                self.ctx.fixtures.public_key,
                "--diagnostics",
            ]
            if self.warm_target
            else []
        )
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-server"),
                "--network",
                self.NET,
                "--ip",
                self.IP_A,
                "--volume",
                f"{self.seed_dir}:/srv/seed:ro",
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                proxy_url,
                "--profile",
                "lan-share",
                "--libp2p-provider",
                "--libp2p-listen",
                f"/ip4/{self.IP_A}/tcp/0",
                "--libp2p-print-peer-address",
                *warm_args,
                *seed_args,
            ]
        )
        if self.warm_target:
            # No LIBP2P-SEED lines to wait for: A publishes from its store only after the
            # scenario warms it. A key-less A must still publish holdings (the store-backed
            # publisher) - that line is the warm scenario's wiring oracle.
            self._await_http_ready("lp-server", self.IP_A, READY_TIMEOUT_S + 45.0)
            alog = self.logs("lp-server")
            m_publishing = re.search(
                r"LAN holdings exchange enabled \(encoding \w+, publishing: (\w+)\)",
                alog,
            )
            self._expect(
                m_publishing is not None and m_publishing.group(1) == "true",
                "store-serve: the key-less lan-share A publishes LAN holdings (the store-backed "
                "publisher, gated on having a store to serve - not on a signing key)",
                f"server log tail: {alog[-900:]!r}",
            )
        else:
            self.server_identity = self._await_server_announce(
                "lp-server", len(self.provider_seeds), READY_TIMEOUT_S + 45.0
            )

    def _await_http_ready(self, role, ip, timeout=READY_TIMEOUT_S):
        port = (
            ORIGIN_PORT
            if role == "origin"
            else PROXY_PORT
            if role == "proxy"
            else DAEMON_PORT
        )
        url = f"http://{ip}:{port}/nix-cache-info"
        deadline = time.time() + timeout
        while True:
            res = run(
                [
                    self._pm,
                    "run",
                    "--rm",
                    "--label",
                    PROJECT_LABEL,
                    "--network",
                    self.NET,
                    self.ctx.image,
                    "python3",
                    "-c",
                    f"import urllib.request;print(urllib.request.urlopen('{url}',timeout={PROBE_ATTEMPT_S:.0f}).status)",
                ],
                check=False,
            )
            if (res.stdout or "").strip() == "200":
                return
            if time.time() > deadline:
                self._dump_logs()
                die(f"lan-serve {role} did not become HTTP-ready at {url}")
            time.sleep(0.4)

    def _await_server_announce(self, role, n_seeds, window_s):
        """Poll for the bare lan-share SERVER's LIBP2P-PROVIDER-ADDR + n_seeds LIBP2P-SEED lines
        (printed only AFTER a successful announce), WITHOUT restarting. Dies LOUD if it exits."""
        deadline = time.time() + window_s
        addr_re = re.compile(r"LIBP2P-PROVIDER-ADDR peer_id=(\S+) addrs=(\S+)")
        seed_re = re.compile(r"LIBP2P-SEED narhash=(\S+) ")
        while time.time() < deadline:
            log = self.logs(role)
            addr = addr_re.search(log)
            seeds = seed_re.findall(log)
            if addr and len(seeds) >= n_seeds:
                return addr.group(1), addr.group(2)
            state = run(
                [self._pm, "inspect", "-f", "{{.State.Status}}", self._c(role)],
                check=False,
            ).stdout.strip()
            if state == "exited":
                self._dump_logs()
                die(
                    f"lan-serve server ({role}) EXITED without announcing - a lan-share could "
                    "not seed+announce+serve on its explicit private-LAN listen (feature broken)"
                )
            time.sleep(0.3)
        self._dump_logs()
        die(f"lan-serve server ({role}) never announced within {window_s:.0f}s")

    def logs(self, role):
        res = run([self._pm, "logs", self._c(role)], check=False)
        return res.stdout + res.stderr

    def _dump_logs(self):
        for role in self.roles():
            res = run([self._pm, "logs", self._c(role)], check=False)
            if res.stdout or res.stderr:
                print(f"--- logs {self._c(role)} ---", file=sys.stderr)
                print(res.stdout, res.stderr, file=sys.stderr)

    def warm_server_store(self, targets, keys, window_s=90.0):
        """Realise `targets` INSIDE A's container, substituting ONLY from A's own daemon
        (loopback), so the paths land in A's /nix/store. A's plain lan-share announce-after-
        fetch then verifies + announces them (wait for the exact target paths)
        and its store-backed holdings publisher pushes them to the LAN. A's own origin
        egress does not matter (the scenario resets the counters before B fetches)."""
        script = _format_client_script(
            subs=f"http://127.0.0.1:{DAEMON_PORT}", keys=keys, targets=targets
        )
        res = run(
            [self._pm, "exec", self._c("lp-server"), "bash", "-c", script],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        parsed = _parse_client(res)
        if parsed.exit_code != 0:
            self._dump_logs()
            die(
                f"store-serve: warming A's store failed (rc={parsed.exit_code}): "
                f"{parsed.stderr[-800:]!r}"
            )
        deadline = time.time() + window_s
        while time.time() < deadline:
            log = self.logs("lp-server")
            announced = set(
                re.findall(
                    r"LAN verified metadata published path=(/nix/store/[^\s]+)", log
                )
            )
            if set(targets) <= announced:
                return
            time.sleep(0.5)
        self._dump_logs()
        die(
            f"store-serve: A never announced the warmed target(s) within {window_s:.0f}s"
        )

    def proxy_reset(self):
        self._post(self._c("proxy"), f"http://127.0.0.1:{PROXY_PORT}/__testproxy/reset")

    def _post(self, container, url):
        py = (
            "import sys,urllib.request\n"
            f"req=urllib.request.Request('{url}',method='POST',data=b'')\n"
            f"sys.stdout.write(str(urllib.request.urlopen(req,timeout={HTTP_HANG_GUARD_S:.0f}).status))\n"
        )
        res = run([self._pm, "exec", container, "python3", "-c", py], check=False)
        try:
            return int((res.stdout or "").strip())
        except ValueError:
            return None

    def proxy_stats(self):
        py = (
            "import sys,urllib.request\n"
            f"sys.stdout.write(urllib.request.urlopen('http://127.0.0.1:{PROXY_PORT}/__testproxy/stats',timeout={HTTP_HANG_GUARD_S:.0f}).read().decode())\n"
        )
        res = run(
            [self._pm, "exec", self._c("proxy"), "python3", "-c", py], check=False
        )
        return _checked_proxy_stats(res.stdout)

    def client_run(self, targets, keys):
        """Realise `targets` with a FRESH client substituting ONLY from consumer B's daemon (its
        routable IP). B peer-fetches the NAR from A cross-host over libp2p."""
        subs = f"http://{self.IP_B}:{DAEMON_PORT}?priority=10"
        script = _format_client_script(subs=subs, keys=keys, targets=targets)
        res = run(
            [
                self._pm,
                "run",
                "--rm",
                "--label",
                PROJECT_LABEL,
                "--network",
                self.NET,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(res)

    def run_negative_control(self, listen):
        """NEGATIVE CONTROL: a bare lan-share with an EXPLICIT non-private --libp2p-listen must FAIL
        LOUD at startup (the guard refuses it). Returns (exit_code, combined_log). Uses --preflight
        NO — the guard runs on the live path; a short-lived foreground run captures the refusal."""
        name = f"{self.prefix}-neg"
        run([self._pm, "rm", "-f", "--ignore", name], check=False)
        res = run(
            [
                self._pm,
                "run",
                "--rm",
                "--label",
                PROJECT_LABEL,
                "--name",
                name,
                "--network",
                self.NET,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                f"http://{self.IP_PROXY}:{PROXY_PORT}",
                "--profile",
                "lan-share",
                "--libp2p-provider",
                "--libp2p-announce-after-fetch",
                "--libp2p-listen",
                listen,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return res.returncode, (res.stdout or "") + (res.stderr or "")

    def stop(self):
        for role in self.roles():
            run([self._pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        run([self._pm, "rm", "-f", "--ignore", f"{self.prefix}-neg"], check=False)
        run([self._pm, "network", "rm", "-f", self.NET], check=False)


class Libp2pIsolationBridgeTopology:
    """TASK-280 AC#4: the DUAL-HOMED-BRIDGE negative control (the codex egress-transitivity exploit
    as a biting e2e). TWO podman networks:

      * LAN net  10.211.34.0/24  (RFC1918 -> the classifier reads any addr here as LAN)
      * PUBLIC net 203.0.113.0/24 (TEST-NET-3 -> genuinely NON-private; the classifier reads any
        addr here as NON-LAN. NB: do NOT use 10.99.0.0/24 — RFC1918 would classify as LAN.)

    Roles:
      * P   (lp-provider)  : `--profile lan-share` (scope `lan-share.v1`), LAN net ONLY, seeds the
                             content key K, LAN-only `--libp2p-listen` on its 10.211.34.x IP,
                             announces K over profile-default mDNS. NO allowlist (the isolated-LAN
                             door admits the seed, mirroring the cross-host-serve server).
      * H   (lp-lan-helper): a same-scope (`lan-share.v1`) LAN leech. It is P's put-quorum peer
                             (a lone-genesis lan-share provider cannot announce without one) AND the
                             POSITIVE CONTROL — H fetches K from P peer-served (0 upstream), proving
                             the lan-share.v1 DHT works, so the P_pub negative below is not vacuous.
      * X   (lp-bridge)    : the malicious/misconfigured DUAL-HOMED same-network bridge. A STANDARD
                             `/bin/daemon-libp2p` on the un-scoped default scope `v1`, on BOTH nets
                             (`--network lan --network public`). P discovers X via mDNS on the LAN;
                             X is wired toward the public side. X reuses the FIXED BOOT identity
                             (LIBP2P_BOOT_SEED_HEX -> LIBP2P_BOOT_PEER_ID) so P_pub can bootstrap to
                             it with an offline-derivable PeerId (no printed-address round-trip).
      * P_pub (lp-public-leech): the public leech, PUBLIC net ONLY, scope `v1`, bootstrapped to X.
                             Runs get_providers(K) then attempts a `/nar` fetch of K. Its only
                             reachable cache upstream is the PUBLIC proxy (the honest public path).

    Support (mirrors every other libp2p topology — an origin+testproxy pair PER net so egress is
    attributable to the net the fetch happened on): lan-origin/lan-proxy on the LAN (P & H
    upstream); pub-origin/pub-proxy on the PUBLIC net (P_pub upstream = "the public internet",
    which legitimately holds K so P_pub's fallback build succeeds byte-identically).

    -- MITIGATIONS UNDER TEST + PER-ORACLE ATTRIBUTION (each oracle is structured so REVERTING the
    named mitigation reddens THAT assertion; the scenario as authored runs the MITIGATED/GREEN
    config, and each oracle's docstring/inline comment states the precise revert that reproduces
    RED-at-HEAD):

      (1) KEY leg  <- AC#3 SCOPE SPLIT. P is on `/nix-p2p/lan-share.v1/kad`; X/P_pub are on
          `/nix-p2p/v1/kad`. Even though P dials X at transport level (X's LAN literal is admitted),
          the scoped kad substream never negotiates, so P's provider record never crosses into the
          v1 DHT -> P_pub's get_providers(K) is EMPTY. REVERT: put the LAN pool (P + H) back on `v1`
          -> the record propagates through X -> P_pub learns K (RED).
      (2) DIAL leg <- FIX#1 exact LAN-provenance grammar (+ the guard-first dial veto). UNIT-proven in
          fabric-libp2p (multiaddr_lan_provenance / multiaddr_is_lan_only reject compound/relay/dns/
          wildcard). NO system oracle (TASK-282 (d), codex re-gate): the former tcpdump sidecar was
          DEAD (tcpdump is excluded from the e2e image by design) and was REMOVED, and a
          `"203.0.113." not in P.log` predicate is VACUOUS (the dial paths emit no address-bearing log,
          and the coarse RUST_LOG maps non-exact-debug to INFO) — so it too was removed. A real
          system-level DIAL bite is tracked in TASK-295.
      (3) SERVE leg <- FIX#2 per-connection serve provenance. A `/nar` arriving over a
          non-LAN-provenance connection is refused. This two-network topology CANNOT force a
          non-LAN-provenance connection INTO P at system level (P is LAN-only-listen; P_pub has no
          route to P). TASK-282 (c): the system oracle is a disclosure-PRESENCE check — P's log contains
          BOTH its LAN-CONFINED disclosure AND "/nar serve gate active" (gated on profile==lan-share);
          removing the disclosure wiring reddens it. It is PRESENCE, NOT ordering (covered by
          disclosure_precedes_serve_gate + the e2e "lan-serve FIX #3" assertion) and NOT the
          `lan_confinement` field. The per-(PeerId,ConnectionId) REFUSAL itself is unit-proven against
          the PRODUCTION accept loop (accept_loop_serves_only_lan_provenance_connections).
      (4) CROSS-SCOPE identify <- FIX#4 identify with_cache_size(0) + protocol_version receive-gate.
          UNIT-proven at the production `Identify(Received)` handler's `identify_admitted_addresses`
          (+ the TASK-282 (a) with_cache_size(0) test). TASK-282 (b): NO system oracle — P never
          connects to cross-scope X (kad does not route to a v1 peer), so the receive-gate never runs
          on X and a system-level identify bite cannot deterministically fire; a flaky/pass-if-absent
          oracle would be decoration, so it was dropped in favour of the unit bites.
      (5) END-TO-END <- the composition. P_pub's fetch of K comes from the PUBLIC upstream (or fails),
          NEVER peer-served from P: pub-proxy.upstream.nar >= 1. REVERT the scope split (#1) -> P_pub
          peer-fetches K from P through the bridge -> pub-proxy.upstream.nar == 0 (RED).

    -- VALIDATION (TASK-280 AC#4 + TASK-282 AC#1, 2026-08-21, rootless podman): RUN and GREEN. The
    two-network rootless join, the dual-homed bridge, the provider announce with H's quorum, and
    P_pub's public-leg bootstrap all work. The scope-split KEY + END-TO-END SYSTEM oracles are proven
    RED-at-HEAD by reverting ONLY the scope split (P+H -> v1): P_pub POSITIVELY learns K
    (`discovered 1 provider record(s) via kad`) and peer-fetches it from P (pub upstream.nar==0),
    the exact codex leak — restored -> GREEN. The DIAL/identify legs are UNIT-mutation-proven at their
    production functions; their system-level single-mitigation RED is entangled by the layered
    defenses (needs a multi-mitigation revert + image rebuild), so they are corroboration/unit, not
    faked system bites. A CI gate (its own e2e job).
    """

    LAN_SUBNET = "10.211.34.0/24"
    PUB_SUBNET = "203.0.113.0/24"
    SUBNETS = (LAN_SUBNET, PUB_SUBNET)
    # LAN net
    IP_LAN_ORIGIN = "10.211.34.13"
    IP_LAN_PROXY = "10.211.34.12"
    IP_P = "10.211.34.11"  # provider: --profile lan-share, seeds K, LAN-only listen
    IP_H = "10.211.34.14"  # lan helper: same-scope quorum + positive control
    IP_X_LAN = "10.211.34.20"  # bridge, LAN leg
    # PUBLIC net
    IP_PUB_ORIGIN = "203.0.113.13"
    IP_PUB_PROXY = "203.0.113.12"
    IP_X_PUB = "203.0.113.20"  # bridge, PUBLIC leg (P_pub bootstraps here)
    IP_P_PUB = "203.0.113.30"  # public leech

    def __init__(self, ctx, name, served_cache, seed_dir, provider_seeds, expect):
        self.ctx = ctx
        self._pm = ctx.podman
        self.prefix = f"{POD_PREFIX}-{name}"
        self.served_cache = served_cache
        self.seed_dir = seed_dir
        self.provider_seeds = tuple(provider_seeds)
        self._expect = expect
        self.LAN_NET = f"{self.prefix}-lan"
        self.PUB_NET = f"{self.prefix}-pub"
        self.provider_identity = None
        # Per-role (network, ip) so a fresh client / probe attaches to the RIGHT net.
        self._role_net_ip = {
            "lp-lan-helper": (self.LAN_NET, self.IP_H),
            "lp-public-leech": (self.PUB_NET, self.IP_P_PUB),
        }

    # ---- lifecycle ----------------------------------------------------------
    def __enter__(self):
        leaked = secret_key_problems(self.served_cache)
        self._expect(
            not leaked,
            "AC#4 (isolation-bridge): no *.sec under the served cache tree (host-side walk)",
            f"leaked: {leaked}",
        )
        if leaked:
            raise RuntimeError(
                f"AC#4 abort (isolation-bridge): secret key(s) {leaked} present"
            )
        self._held = create_on_address_plan(self)
        return self

    def __exit__(self, *_exc):
        self._held.close()

    def _c(self, role):
        return f"{self.prefix}-{role}"

    def roles(self):
        return [
            "lan-origin",
            "lan-proxy",
            "lp-provider",
            "lp-lan-helper",
            "lp-bridge",
            "lp-public-leech",
            "pub-origin",
            "pub-proxy",
        ]

    def _create(self):
        pm = self._pm
        for role in self.roles():
            run([pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        # Two networks with DISTINCT subnets (10.211.34.0/24 is shared with the cross-host-serve
        # topology; `address_plan_lock` keeps the two from coexisting across concurrent runs). Both are needed: the LAN net is RFC1918 (classifies LAN), the PUBLIC
        # net is TEST-NET-3 (classifies NON-LAN) — the whole exploit hinges on that split.
        run([pm, "network", "rm", "-f", self.LAN_NET], check=False)
        run([pm, "network", "rm", "-f", self.PUB_NET], check=False)
        run(
            [
                pm,
                "network",
                "create",
                "--label",
                PROJECT_LABEL,
                "--disable-dns",
                "--subnet",
                self.LAN_SUBNET,
                self.LAN_NET,
            ]
        )
        run(
            [
                pm,
                "network",
                "create",
                "--label",
                PROJECT_LABEL,
                "--disable-dns",
                "--subnet",
                self.PUB_SUBNET,
                self.PUB_NET,
            ]
        )

        lan_proxy_url = f"http://{self.IP_LAN_PROXY}:{PROXY_PORT}"
        pub_proxy_url = f"http://{self.IP_PUB_PROXY}:{PROXY_PORT}"

        # --- support: origin + testproxy PER net (both fronting the SAME served cache, which holds
        #     K; the PUBLIC pair is the honest "public internet" P_pub legitimately falls back to).
        self._run_origin("lan-origin", self.LAN_NET, self.IP_LAN_ORIGIN)
        self._run_proxy(
            "lan-proxy", self.LAN_NET, self.IP_LAN_PROXY, self.IP_LAN_ORIGIN
        )
        self._run_origin("pub-origin", self.PUB_NET, self.IP_PUB_ORIGIN)
        self._run_proxy(
            "pub-proxy", self.PUB_NET, self.IP_PUB_PROXY, self.IP_PUB_ORIGIN
        )
        self._await_http_ready("lan-origin", self.LAN_NET, self.IP_LAN_ORIGIN)
        self._await_http_ready("lan-proxy", self.LAN_NET, self.IP_LAN_PROXY)
        self._await_http_ready("pub-origin", self.PUB_NET, self.IP_PUB_ORIGIN)
        self._await_http_ready("pub-proxy", self.PUB_NET, self.IP_PUB_PROXY)

        # --- H FIRST: the same-scope LAN helper comes up mDNS-live so it is P's put-quorum peer the
        #     moment P announces (a lone-genesis lan-share provider needs a same-scope peer). It is a
        #     consume-only leech that JOINS P's frozen pool by passing --libp2p-scope lan-share.v1
        #     EXPLICITLY (SCOPE = AUDIENCE: the pool agrees on lan-share.v1 regardless of role).
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-lan-helper"),
                "--network",
                self.LAN_NET,
                "--ip",
                self.IP_H,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                lan_proxy_url,
                "--libp2p-router",  # quorum peer: a kad SERVER holding no content
                "--libp2p-mdns",
                "--libp2p-listen",
                f"/ip4/{self.IP_H}/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-scope",
                LIBP2P_LAN_SHARE_SCOPE,
            ]
        )
        self._await_http_ready("lp-lan-helper", self.LAN_NET, self.IP_H)

        # --- X (bridge): dual-homed STANDARD v1 node. A wildcard listen binds BOTH interface addrs
        #     (10.211.34.20 + 203.0.113.20); X is NOT a lan-share node so no isolation guard applies
        #     to its bind. mDNS lets P discover it on the LAN; the FIXED BOOT identity makes X's
        #     PeerId offline-derivable so P_pub can bootstrap to /ip4/203.0.113.20/... with a known
        #     PeerId. The dummy bootstrap entry mirrors the genesis BOOT node (kad self-lookup fails
        #     best-effort; the node still binds and routes). X reaches a cache upstream on either leg.
        # VALIDATED (2026-08-20, rootless podman): `--network lan --network public` attaches BOTH
        #   NICs and the `--network <net>:ip=<addr>` pin form is accepted by rootless netavark here, so
        #   IP_X_LAN/IP_X_PUB address X's REAL interfaces (P_pub's bootstrap to IP_X_PUB and the LAN
        #   readiness probe on IP_X_LAN both succeed). The daemon accepts the wildcard
        #   --libp2p-listen (X binds and routes). STILL OPEN (identify non-vacuity, below): whether X
        #   then ADVERTISES the concrete 203.0.113.20 to P over identify is NOT directly observed — the
        #   DIAL/identify GREEN is consistent with "advertised-then-filtered" OR "never advertised".
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-bridge"),
                "--network",
                f"{self.LAN_NET}:ip={self.IP_X_LAN}",
                "--network",
                f"{self.PUB_NET}:ip={self.IP_X_PUB}",
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                pub_proxy_url,
                "--libp2p-mdns",
                "--libp2p-listen",
                f"/ip4/0.0.0.0/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-bootstrap",
                f"{LIBP2P_DUMMY_PEER}@/ip4/127.0.0.1/tcp/1",
                # A kad SERVER that holds no content (the composite BOOT was a kad server;
                # a profile-less daemon-libp2p is a consume-only kad CLIENT, which cannot
                # satisfy a provider's put quorum).
                "--libp2p-router",
                "--libp2p-identity-seed",
                LIBP2P_BOOT_SEED_HEX,
                "--libp2p-scope",
                LIBP2P_DEFAULT_SCOPE,
            ]
        )
        # X has no HTTP daemon path we depend on for gating besides liveness; a readiness probe on
        # its LAN leg confirms it booted. TODO(TASK-280 validate): pick whichever leg podman makes
        # the primary /nix-cache-info route; the LAN leg is asserted here.
        self._await_http_ready("lp-bridge", self.LAN_NET, self.IP_X_LAN)

        # --- P_pub (public leech): PUBLIC net only, scope v1, bootstrapped to X's PUBLIC leg with
        #     X's offline-derivable PeerId. NO --libp2p-provider-addr injection: it must LEARN K only
        #     via get_providers over the DHT X bridges. Its upstream is the PUBLIC proxy.
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-public-leech"),
                "--network",
                self.PUB_NET,
                "--ip",
                self.IP_P_PUB,
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                pub_proxy_url,
                "--libp2p-leech",
                "--libp2p-listen",
                f"/ip4/{self.IP_P_PUB}/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-bootstrap",
                f"{LIBP2P_BOOT_PEER_ID}@/ip4/{self.IP_X_PUB}/tcp/{LIBP2P_BASE_PORT}",
                "--libp2p-scope",
                LIBP2P_DEFAULT_SCOPE,
            ]
        )
        self._await_http_ready("lp-public-leech", self.PUB_NET, self.IP_P_PUB)

        # --- P (provider) LAST: bare --profile lan-share, seeds K on an EXPLICIT private-LAN listen
        #     (the isolated-LAN door admits the seed), mDNS is the profile default (NO
        #     --libp2p-bootstrap / --libp2p-scope: it derives the FROZEN lan-share.v1). Announces to
        #     the lan-share.v1 DHT (quorum via H).
        seed_args = []
        for s in self.provider_seeds:
            seed_args += ["--libp2p-seed-nar", f"{s.nar_hash}=/srv/seed/{s.filename}"]
        run(
            [
                pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c("lp-provider"),
                "--network",
                self.LAN_NET,
                "--ip",
                self.IP_P,
                "--volume",
                f"{self.seed_dir}:/srv/seed:ro",
                # TASK-282 (d): no RUST_LOG on P. The dial/connection paths emit no address-bearing log
                # (and the daemon's coarse RUST_LOG maps anything but exact debug/trace to INFO anyway),
                # so a log predicate could not observe a public dial — there is no DIAL system oracle
                # (see ORACLE 2). P's SERVE disclosure lines are `println!`, emitted without RUST_LOG.
                self.ctx.image,
                "/bin/daemon-libp2p",
                "--listen",
                f"0.0.0.0:{DAEMON_PORT}",
                "--upstream",
                lan_proxy_url,
                "--profile",
                "lan-share",
                "--libp2p-provider",
                "--libp2p-listen",
                f"/ip4/{self.IP_P}/tcp/0",
                "--libp2p-print-peer-address",
                *seed_args,
            ]
        )

        # TASK-282 (d) — the DIAL-leg tcpdump sidecar was REMOVED (resolve-by-removal). It launched
        # `/bin/tcpdump`, but the e2e image DELIBERATELY excludes tcpdump/iproute2 (flake.nix: "Keep
        # tcpdump/iproute2 out of the normal e2e image: they are evidence tools, not runtime
        # dependencies of nix-p2p"), so the sidecar NEVER started since TASK-280 created it and its
        # oracle `len(public_syns)==0` always passed VACUOUSLY on an empty capture. That tcpdump is
        # absent from the image is BY ITSELF sufficient to establish the sidecar was dead; adding
        # tcpdump was rejected because it contradicts that deliberate image-minimization invariant.
        # The DIAL mitigation is UNIT-proven (the LAN-provenance multiaddr grammar in fabric-libp2p);
        # there is no system-level DIAL oracle (see ORACLE 2), tracked in TASK-295.

        self.provider_identity = self._await_provider_announce(
            "lp-provider", len(self.provider_seeds), READY_TIMEOUT_S + 45.0
        )

    # ---- container spawn helpers -------------------------------------------
    def _run_origin(self, role, net, ip):
        run(
            [
                self._pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c(role),
                "--network",
                net,
                "--ip",
                ip,
                "--volume",
                f"{self.served_cache}:/srv/cache:ro",
                self.ctx.image,
                "python3",
                "-m",
                "http.server",
                str(ORIGIN_PORT),
                "--bind",
                "0.0.0.0",
                "--directory",
                "/srv/cache",
            ]
        )

    def _run_proxy(self, role, net, ip, origin_ip):
        run(
            [
                self._pm,
                "run",
                "-d",
                "--label",
                PROJECT_LABEL,
                "--name",
                self._c(role),
                "--network",
                net,
                "--ip",
                ip,
                self.ctx.image,
                "/bin/testproxy",
                "--listen",
                f"0.0.0.0:{PROXY_PORT}",
                "--upstream",
                f"http://{origin_ip}:{ORIGIN_PORT}",
                "--cache-dir",
                "/tmp/proxy-cache",
            ]
        )

    def _await_http_ready(self, role, net, ip, timeout=READY_TIMEOUT_S):
        port = (
            ORIGIN_PORT
            if role.endswith("origin")
            else (PROXY_PORT if role.endswith("proxy") else DAEMON_PORT)
        )
        url = f"http://{ip}:{port}/nix-cache-info"
        deadline = time.time() + timeout
        while True:
            res = run(
                [
                    self._pm,
                    "run",
                    "--rm",
                    "--label",
                    PROJECT_LABEL,
                    "--network",
                    net,
                    self.ctx.image,
                    "python3",
                    "-c",
                    f"import urllib.request;print(urllib.request.urlopen('{url}',timeout={PROBE_ATTEMPT_S:.0f}).status)",
                ],
                check=False,
            )
            if (res.stdout or "").strip() == "200":
                return
            if time.time() > deadline:
                self._dump_logs()
                die(f"isolation-bridge {role} did not become HTTP-ready at {url}")
            time.sleep(0.4)

    def _await_provider_announce(self, role, n_seeds, window_s):
        """Poll for P's LIBP2P-PROVIDER-ADDR + n_seeds LIBP2P-SEED lines (printed only AFTER a
        successful announce; the announce needs H's put-quorum). Dies LOUD if P exits or never
        announces — a lone lan-share provider that cannot announce is a broken premise, NOT a green.
        """
        deadline = time.time() + window_s
        addr_re = re.compile(r"LIBP2P-PROVIDER-ADDR peer_id=(\S+) addrs=(\S+)")
        seed_re = re.compile(r"LIBP2P-SEED narhash=(\S+) ")
        while time.time() < deadline:
            log = self.logs(role)
            addr = addr_re.search(log)
            seeds = seed_re.findall(log)
            if addr and len(seeds) >= n_seeds:
                return addr.group(1), addr.group(2)
            state = run(
                [self._pm, "inspect", "-f", "{{.State.Status}}", self._c(role)],
                check=False,
            ).stdout.strip()
            if state == "exited":
                self._dump_logs()
                die(
                    f"isolation-bridge provider ({role}) EXITED without announcing — a lan-share "
                    "provider could not seed+announce with its same-scope LAN quorum peer H "
                    "(broken premise; NOT a pass)"
                )
            time.sleep(0.3)
        self._dump_logs()
        die(
            f"isolation-bridge provider ({role}) never announced within {window_s:.0f}s"
        )

    # ---- observation helpers -----------------------------------------------
    def logs(self, role):
        res = run([self._pm, "logs", self._c(role)], check=False)
        return res.stdout + res.stderr

    def _dump_logs(self):
        for role in self.roles():
            res = run([self._pm, "logs", self._c(role)], check=False)
            if res.stdout or res.stderr:
                print(f"--- logs {self._c(role)} ---", file=sys.stderr)
                print(res.stdout, res.stderr, file=sys.stderr)

    # (TASK-282 (d): the `dial_pcap_*` helpers were removed with the dead tcpdump sidecar — see the
    #  resolve-by-removal note in `_create`. The DIAL leg is UNIT-proven only; no system oracle (295).)

    def _proxy_container(self, which):
        return self._c("lan-proxy") if which == "lan" else self._c("pub-proxy")

    def _post(self, container, url):
        py = (
            "import sys,urllib.request\n"
            f"req=urllib.request.Request('{url}',method='POST',data=b'')\n"
            f"sys.stdout.write(str(urllib.request.urlopen(req,timeout={HTTP_HANG_GUARD_S:.0f}).status))\n"
        )
        res = run([self._pm, "exec", container, "python3", "-c", py], check=False)
        try:
            return int((res.stdout or "").strip())
        except ValueError:
            return None

    def proxy_reset(self, which):
        status = self._post(
            self._proxy_container(which),
            f"http://127.0.0.1:{PROXY_PORT}/__testproxy/reset",
        )
        if status != 200:
            self._dump_logs()
            die(f"isolation-bridge {which} proxy reset returned {status}, expected 200")

    def proxy_stats(self, which):
        py = (
            "import sys,urllib.request\n"
            f"sys.stdout.write(urllib.request.urlopen('http://127.0.0.1:{PROXY_PORT}/__testproxy/stats',timeout={HTTP_HANG_GUARD_S:.0f}).read().decode())\n"
        )
        res = run(
            [self._pm, "exec", self._proxy_container(which), "python3", "-c", py],
            check=False,
        )
        return _checked_proxy_stats(res.stdout)

    def dump_positive_control_failure(self, client, stats, target, expected_hash):
        """Preserve a failed peer-transfer premise before teardown or the public phase."""
        print(
            "isolation-bridge positive-control diagnostics: "
            + json.dumps(
                {
                    "target": target,
                    "expected_narhash": expected_hash,
                    "provider_identity": self.provider_identity,
                    "client_exit": client.exit_code,
                    "client_stdout": client.stdout,
                    "client_stderr": client.stderr,
                    "lan_stats": stats,
                }
            ),
            file=sys.stderr,
        )
        self._dump_logs()
        for role in ("lp-provider", "lp-lan-helper"):
            state = run(
                [self._pm, "inspect", "--format", "{{json .State}}", self._c(role)],
                check=False,
            )
            print(f"{role} state: {state.stdout} {state.stderr}", file=sys.stderr)
        for which in ("lan", "pub"):
            py = (
                "import urllib.request\n"
                f"print(urllib.request.urlopen('http://127.0.0.1:{PROXY_PORT}/__testproxy/log',timeout={HTTP_HANG_GUARD_S:.0f}).read().decode())\n"
            )
            records = run(
                [self._pm, "exec", self._proxy_container(which), "python3", "-c", py],
                check=False,
            )
            print(
                f"{which} proxy requests: {records.stdout} {records.stderr}",
                file=sys.stderr,
            )

    def client_run(self, role, targets, keys):
        """Realise `targets` with a FRESH client substituting ONLY from `role`'s daemon, on `role`'s
        OWN net. For `lp-public-leech` this drives P_pub's get_providers(K)+/nar path; the call
        BLOCKS until the build completes, and the daemon consults the peer path (find_providers ->
        terminal Found/Miss/Unavailable) BEFORE any upstream fallback — so completion is a genuine
        TERMINAL-event wait on the query, not a fixed sleep (a Miss returns before upstream is even
        tried; see daemon-core/src/peer_source.rs)."""
        net, ip = self._role_net_ip[role]
        subs = f"http://{ip}:{DAEMON_PORT}?priority=10"
        script = _format_client_script(subs=subs, keys=keys, targets=targets)
        res = run(
            [
                self._pm,
                "run",
                "--rm",
                "--label",
                PROJECT_LABEL,
                "--network",
                net,
                self.ctx.image,
                "bash",
                "-c",
                script,
            ],
            check=False,
            timeout=CLIENT_HANG_GUARD_S,
        )
        return _parse_client(res)

    def stop(self):
        for role in self.roles():
            run([self._pm, "rm", "-f", "--ignore", self._c(role)], check=False)
        run([self._pm, "network", "rm", "-f", self.LAN_NET], check=False)
        run([self._pm, "network", "rm", "-f", self.PUB_NET], check=False)


# Single-user client: realise into the container's own store, then report
# NarHash for the byte oracle. Markers delimit machine-readable output.
def _client_barrier_cmd(*, start_at_ns: int = 0, explicit_barrier: bool = False) -> str:
    if explicit_barrier:
        if start_at_ns != 0:
            raise ValueError("start_at_ns and explicit_barrier are mutually exclusive")
        return f'echo "{BARRIER_READY_MARKER}"; IFS= read -r _ || true'
    return f'while [ {int(start_at_ns)} -gt "$(date +%s%N)" ]; do sleep 0.02; done'


def _format_client_script(
    *,
    subs: str,
    keys: str,
    targets: list[str],
    jobs: int = 1,
    conns: int = 1,
    start_at_ns: int = 0,
    explicit_barrier: bool = False,
) -> str:
    return _CLIENT_SCRIPT.format(
        subs=subs,
        keys=keys,
        targets=" ".join(targets),
        jobs=jobs,
        conns=conns,
        barrier_cmd=_client_barrier_cmd(
            start_at_ns=start_at_ns, explicit_barrier=explicit_barrier
        ),
    )


_CLIENT_SCRIPT = r"""
set -uo pipefail
export XDG_CACHE_HOME=/tmp/nixcache
rm -rf "$XDG_CACHE_HOME"; mkdir -p "$XDG_CACHE_HOME"
common=(
  --option substituters "{subs}"
  --option trusted-public-keys "{keys}"
  --option require-sigs true
  --option max-substitution-jobs {jobs}
  --option http-connections {conns}
  --option narinfo-cache-positive-ttl 0
  --option narinfo-cache-negative-ttl 0
  --option substitute true
)
# CONCURRENCY BARRIER (task-18). Every client of one sweep point waits for the
# same host wall-clock instant before realising. MEASURED rationale, not an
# assumed one: launching the fleet is already asynchronous, and a mutation run
# with the barrier disabled still saw full overlap at N=6 - so the barrier is
# JITTER insurance, not a fix for serialised launches. It matters because the
# workload itself is ~150 ms while container start varies by hundreds of ms, so
# without a shared instant a slow-starting container can miss the window
# entirely. What actually GUARANTEES the concurrency is the sweep's measured
# overlap of the T0/T1 epochs below (all containers share the host clock), which
# invalidates the point when the fleet did not really run at once.
# `{barrier_cmd}` either passes through immediately (`start_at_ns=0`), waits
# for a host wall-clock instant, or performs an explicit ready/go handshake.
{barrier_cmd}
T0=$(date +%s%N)
nix-store --realise "${{common[@]}}" {targets} >/tmp/realised 2>/tmp/err
RC=$?
T1=$(date +%s%N)
echo "REALISE_RC=$RC"
# IN-CONTAINER realise duration. The host-side wall clock of `podman run`
# includes container create/start/teardown (~0.5-1 s, and it grows with how
# many containers are starting at once) - folding that into a latency-vs-N
# scaling law would fit the CONTAINER RUNTIME's scaling, not the product's.
# task-18 fits this number and reports the host-side one beside it. T0/T1 are
# absolute so overlap between concurrent clients is computable host-side.
echo "REALISE_NS=$((T1-T0))"
echo "REALISE_T0_NS=$T0"
echo "REALISE_T1_NS=$T1"
cat /tmp/err >&2
# The knobs nix ACTUALLY resolved, not the ones we passed (TESTING.md
# client-knobs rule: a knob sweep whose knob never landed is a vacuous sweep,
# so task-18 asserts this section as the axis PRECONDITION). One `config show
# <name>` per knob, filtered by NOTHING: `grep` is NOT in this image (the same
# missing-binary trap that made an earlier in-container oracle return rc=127 and
# pass unconditionally), so the selection happens through nix itself and the
# parsing happens host-side. A failed query yields an empty value, which the
# sweep reads as UNCONFIRMED - never as "the knob took".
echo "===KNOBS_BEGIN==="
echo "max-substitution-jobs = $(nix --extra-experimental-features nix-command \
  config show max-substitution-jobs "${{common[@]}}" 2>/dev/null)"
echo "http-connections = $(nix --extra-experimental-features nix-command \
  config show http-connections "${{common[@]}}" 2>/dev/null)"
echo "===KNOBS_END==="
# path-info per target, tolerating the ones that did NOT realise (the absent
# path in the 404 scenario): a realised sibling must still be measurable even
# when the overall realise exits nonzero. Local paths need no substituter opts.
echo "===PATHINFO_BEGIN==="
python3 - {targets} <<'PY'
import json, subprocess, sys

merged = {{}}
for path in sys.argv[1:]:
    result = subprocess.run(
        ["nix", "path-info", "--json", path], capture_output=True, text=True
    )
    if result.returncode == 0:
        try:
            merged.update(json.loads(result.stdout))
        except ValueError:
            pass
print(json.dumps(merged))
PY
echo "===PATHINFO_END==="
# Per target, INSIDE this container's store: PHYSICAL presence (os.path.lexists, independent of
# Nix registration) AND Nix registration-VALIDITY (`nix-store --check-validity`). Emitted as
# `{{"present": {{path: bool}}, "valid": {{path: "valid"|"invalid"|"unknown"}}}}` and parsed
# host-side. The classification is TRI-STATE and does NOT read every nonzero exit as "invalid":
# rc==0 -> "valid"; rc!=0 AND check-validity actually reported the path not valid (its documented
# "is not valid" response for a well-formed path) -> "invalid"; any other nonzero/operational error
# -> "unknown" (fail-closed - never laundered into "invalid"). The real returncode + stderr are
# read via subprocess (no pipe), so the signal is the tool's own. The absent-arm oracle gates on
# an explicit "invalid"; `present` is informational (stock Nix leaves a harmless UNREGISTERED
# residue at the target after a failed mid-body substitution - see the scenario).
echo "===PHYSPATH_BEGIN==="
python3 - {targets} <<'PY'
import json, os, subprocess, sys

present = {{p: os.path.lexists(p) for p in sys.argv[1:]}}
valid = {{}}
for p in sys.argv[1:]:
    proc = subprocess.run(
        ["nix-store", "--check-validity", p], capture_output=True, text=True
    )
    if proc.returncode == 0:
        valid[p] = "valid"
    elif "is not valid" in proc.stderr:
        # check-validity RAN and reported this well-formed path unregistered/not valid,
        # distinct from a generic operational failure (which stays "unknown", fail-closed).
        valid[p] = "invalid"
    else:
        valid[p] = "unknown"
print(json.dumps({{"present": present, "valid": valid}}))
PY
echo "===PHYSPATH_END==="
"""

# Daemon-enforcement client: start nix-daemon as root with a per-scenario
# system config, then realise as the untrusted `client` user via NIX_REMOTE.
_CLIENT_DAEMON_SCRIPT = r"""
set -uo pipefail
export NIX_CONF_DIR=/run/nixconf
mkdir -p "$NIX_CONF_DIR" /nix/var/nix/daemon-socket
cat > "$NIX_CONF_DIR/nix.conf" <<EOF
experimental-features = nix-command flakes
sandbox = false
build-users-group =
require-sigs = true
trusted-users = root
trusted-public-keys = {sys_keys}
substituters = {subs}
EOF
nix-daemon >/tmp/daemon.log 2>&1 &
for _ in $(seq 1 200); do
  [ -S /nix/var/nix/daemon-socket/socket ] && break
  sleep 0.05
done
mkdir -p /tmp/ch/cache && chmod -R 1777 /tmp/ch
set +e
# setpriv, NOT runuser/su: those pull in PAM, which aborts ("Critical error -
# immediate abort") with no PAM stack in this minimal image. setpriv drops to
# the UNTRUSTED uid 1000 with no PAM. The daemon (container root) enforces its
# own require-sigs/trusted-public-keys and ignores this caller's keys.
env NIX_REMOTE=daemon HOME=/tmp/ch XDG_CACHE_HOME=/tmp/ch/cache \
  setpriv --reuid 1000 --regid 1000 --clear-groups \
  nix-store --realise {target} \
    --option trusted-public-keys "{caller_keys}" \
    --option require-sigs true >/tmp/out 2>/tmp/err
RC=$?
set -e
echo "REALISE_RC=$RC"
cat /tmp/err >&2
echo "===PATHINFO_BEGIN==="
echo '[]'
echo "===PATHINFO_END==="
"""


def _parse_client(result) -> ClientResult:
    stdout = result.stdout
    # Fail-closed: 'unknown' must NEVER read as success. The client script echoes
    # REALISE_RC=<n> after its `nix build`; if that marker is absent the client
    # exited before it ran (codex re-gate: a client exiting 99 before nix-daemon
    # started left exit_code defaulting to 0, so the positive-control scenario
    # stayed green while the build never happened). A missing marker, or a podman
    # outer failure overriding a claimed success, both resolve to failure.
    realise_rc = None
    for line in stdout.splitlines():
        if line.startswith("REALISE_RC="):
            with contextlib.suppress(ValueError):
                realise_rc = int(line.split("=", 1)[1])
    outer_rc = getattr(result, "returncode", 0)
    if realise_rc is None:
        # No marker: cannot prove success. Trust an outer failure; a 0 outer rc
        # without the marker is still unproven -> sentinel failure (111).
        exit_code = outer_rc if outer_rc != 0 else 111
    elif outer_rc != 0 and realise_rc == 0:
        # Client claimed success but podman itself failed -> the failure wins.
        exit_code = outer_rc
    else:
        exit_code = realise_rc
    path_info: dict = {}
    begin = stdout.find("===PATHINFO_BEGIN===")
    end = stdout.find("===PATHINFO_END===")
    if begin != -1 and end != -1:
        blob = stdout[begin + len("===PATHINFO_BEGIN===") : end].strip()
        with contextlib.suppress(ValueError):
            path_info = json.loads(blob)
    present: dict = {}
    valid: dict = {}
    phys = _section(stdout, "PHYSPATH")
    if phys is not None:
        with contextlib.suppress(ValueError):
            blob = json.loads(phys)
            if isinstance(blob, dict):
                present = blob.get("present") or {}
                valid = blob.get("valid") or {}
    return ClientResult(
        exit_code=exit_code,
        stdout=stdout,
        stderr=result.stderr,
        path_info=path_info,
        present=present,
        valid=valid,
    )


# ---- crash-suite driver additions (task-7) ---------------------------------
#
# A background client (so the daemon can be killed/frozen mid-build) and the crash
# client script (base realise + optional post-crash integrity/orphan/verify
# trailer). The scenarios themselves live in the SCENARIOS block below.

# The crash client: same knobs as `_CLIENT_SCRIPT` plus a per-scenario
# `{extra_opts}` slot (e.g. a pinned `stalled-download-timeout`), and an ORPHANS
# scan so every crash run can be checked for store residue. Kept SEPARATE from
# `_CLIENT_SCRIPT` so the crash-specific slots never perturb the base scenarios.
_CRASH_CLIENT_SCRIPT = r"""
set -uo pipefail
export XDG_CACHE_HOME=/tmp/nixcache
rm -rf "$XDG_CACHE_HOME"; mkdir -p "$XDG_CACHE_HOME"
common=(
  --option substituters "{subs}"
  --option trusted-public-keys "{keys}"
  --option require-sigs true
  --option max-substitution-jobs 1
  --option http-connections 1
  --option narinfo-cache-positive-ttl 0
  --option narinfo-cache-negative-ttl 0
  --option substitute true
  {extra_opts}
)
nix-store --realise "${{common[@]}}" {targets} >/tmp/realised 2>/tmp/err
RC=$?
echo "REALISE_RC=$RC"
cat /tmp/err >&2
echo "===PATHINFO_BEGIN==="
python3 - {targets} <<'PY'
import json, subprocess, sys

merged = {{}}
for path in sys.argv[1:]:
    result = subprocess.run(
        ["nix", "path-info", "--json", path], capture_output=True, text=True
    )
    if result.returncode == 0:
        try:
            merged.update(json.loads(result.stdout))
        except ValueError:
            pass
print(json.dumps(merged))
PY
echo "===PATHINFO_END==="
echo "===ORPHANS_BEGIN==="
# Store residue an interrupted import could leave: in-progress `.tmp*` additions
# and the trash dir. A clean run leaves neither. `ls` (coreutils) only.
ls -1d /nix/store/.tmp* 2>/dev/null || true
ls -1 /nix/store/trash 2>/dev/null || true
echo "===ORPHANS_END==="
"""

# Appended when `integrity=True`: prove the surviving store path is intact via
# Nix's OWN content check (`nix-store --verify-path` recomputes the NAR hash and
# compares it to the registered one), THEN corrupt a byte and show the same
# check goes RED - the AC#3 bite, self-contained in one container run.
_INTEGRITY_TRAILER = r"""
echo "===VERIFY_CLEAN_BEGIN==="
nix-store --verify-path {targets} 2>&1
echo "VERIFY_CLEAN_RC=$?"
echo "===VERIFY_CLEAN_END==="
echo "===VERIFY_CORRUPT_BEGIN==="
python3 - {targets} <<'PY'
import os, sys
# Corrupt ONE byte inside the first realised path so the on-disk content no
# longer matches its registered NarHash. Runs as container root, which may write
# read-only store files; chmod first anyway so the intent is explicit.
for path in sys.argv[1:]:
    target = path if os.path.isfile(path) else None
    if target is None:
        for root, _dirs, files in os.walk(path):
            if files:
                target = os.path.join(root, files[0])
                break
    if target is None:
        print("NO_FILE_TO_CORRUPT", path)
        continue
    try:
        os.chmod(target, 0o644)
    except OSError:
        pass
    with open(target, "ab") as handle:
        handle.write(b"\xff")
    print("CORRUPTED", target)
    break
PY
nix-store --verify-path {targets} 2>&1
echo "VERIFY_CORRUPT_RC=$?"
echo "===VERIFY_CORRUPT_END==="
"""


class BackgroundClient:
    """A `client_run` in flight. `wait_result` blocks for completion and parses
    the same `ClientResult` the synchronous path returns, so a crash scenario
    reads the outcome identically - only the KILL happens in between."""

    def __init__(self, popen: subprocess.Popen):
        self._popen = popen
        self._pre_stdout: list[str] = []

    def running(self) -> bool:
        return self._popen.poll() is None

    def await_barrier_ready(self) -> bool:
        """Read stdout lines until the client emits BARRIER_READY, preserving any
        non-marker lines for `wait_result`. Returns False on early EOF."""
        stdout = self._popen.stdout
        if stdout is None:
            return False
        for line in stdout:
            if line.strip() == BARRIER_READY_MARKER:
                return True
            self._pre_stdout.append(line)
        return False

    def release_barrier(self) -> None:
        """Unblock a client waiting on the explicit stdin barrier and close stdin."""
        stdin = self._popen.stdin
        if stdin is None:
            return
        self._popen.stdin = None
        try:
            stdin.write("GO\n")
            stdin.flush()
        except OSError:
            pass
        finally:
            with contextlib.suppress(OSError):
                stdin.close()

    def wait_result(self, timeout: float = CLIENT_HANG_GUARD_S) -> ClientResult:
        try:
            stdout, stderr = self._popen.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            self._popen.kill()
            stdout, stderr = self._popen.communicate()
            # Fail-closed: a timed-out background client proved nothing.
            faux = types.SimpleNamespace(
                stdout="".join(self._pre_stdout) + (stdout or ""),
                stderr=(stderr or "") + "\n[harness: client timed out]",
                returncode=124,
            )
            return _parse_client(faux)
        faux = types.SimpleNamespace(
            stdout="".join(self._pre_stdout) + (stdout or ""),
            stderr=stderr or "",
            returncode=self._popen.returncode,
        )
        return _parse_client(faux)


def release_explicit_barrier(clients: list[BackgroundClient], timeout: float) -> int:
    """Wait until every client signals BARRIER_READY (or exits / times out), then
    release all of them together so overlap holds regardless of host load."""
    ready = [False] * len(clients)

    def wait_one(idx: int, client: BackgroundClient) -> None:
        ready[idx] = client.await_barrier_ready()

    threads = [
        threading.Thread(target=wait_one, args=(i, c), daemon=True)
        for i, c in enumerate(clients)
    ]
    for t in threads:
        t.start()
    deadline = time.monotonic() + timeout
    try:
        for t in threads:
            remaining = max(0.0, deadline - time.monotonic())
            t.join(timeout=remaining)
    finally:
        for c in clients:
            c.release_barrier()
    return sum(ready)


def _host_nar_size(fixtures: Fixtures, attr: str) -> int:
    """The on-disk NAR file size at the origin = the wire bytes for an
    UNCOMPRESSED payload (`big` is uncompressed by fixture design), so it is both
    the Content-Length the client sees and the 100%-of-transfer mark."""
    return (fixtures.cache / fixtures.entry(attr)["url"]).stat().st_size


# Upper bound on waiting for the held NAR. The client cannot finish the NAR
# without reaching the hold, so the wait normally ends at the hold or when the
# client exits; this only bounds a wedged client, below the CI job timeout.
HELD_NAR_DEADLINE_S = 900.0


def _daemon_action_at_bytes(
    pod: Pod,
    client: BackgroundClient,
    threshold: int,
    action: str,
    *,
    role: str = "daemon",
) -> int:
    """Fire `action` ("kill" or "pause") on daemon `role` while the proxy holds the
    NAR stream at `threshold` bytes, and return the held offset (0 if the client
    exited first or nothing was held by the deadline - the caller asserts the
    offset, so a miss fails loudly).

    The caller arms `hold_nar_at_bytes=<threshold>` BEFORE starting the client and
    clears the faults after this returns, which releases the stream. While held,
    the transfer cannot finish, so the action lands mid-body at a known offset no
    matter how slowly the host schedules the client or this poll. There is no
    short deadline: on a loaded host the client can take minutes to reach the
    NAR. `role` is "daemon" for the single-daemon crash suite (task-7) and
    "daemon-2" (etc.) for a middle-of-chain kill (task-11)."""
    fire = {"kill": pod.kill, "pause": pod.pause}[action]
    deadline = time.monotonic() + HELD_NAR_DEADLINE_S
    while time.monotonic() < deadline:
        held_at = pod.proxy_held_at()
        if held_at is not None:
            if held_at < threshold:
                die(f"proxy held the NAR at {held_at}, before the armed {threshold}")
            fire(role)
            return held_at
        if not client.running():
            print("  client exited before the proxy held any NAR stream", flush=True)
            return 0
        time.sleep(0.05)
    return 0


def _kill_daemon_at_bytes(pod: Pod, client: BackgroundClient, threshold: int) -> int:
    """SIGKILL the daemon while the proxy holds the NAR at `threshold` bytes."""
    return _daemon_action_at_bytes(pod, client, threshold, "kill")


def _stall_daemon_at_bytes(pod: Pod, client: BackgroundClient, threshold: int) -> int:
    """FREEZE (pause) the daemon while the NAR is held at `threshold` - the
    SIGSTOP stall (no RST/FIN)."""
    return _daemon_action_at_bytes(pod, client, threshold, "pause")


def _daemon_reachable_at(index: int, timeout: float = HTTP_HANG_GUARD_S) -> bool:
    """True iff daemon #index (1-based) answers /nix-cache-info on its host
    port - the chain counterpart of `daemon_reachable`, used to confirm a
    middle daemon really died after a kill."""
    port = HOST_DAEMON + (index - 1)
    try:
        status, _ = http_get(f"http://127.0.0.1:{port}/nix-cache-info", timeout)
    except OSError:
        return False
    return status == 200


def _kill_daemon_at_held_narinfo(
    pod: Pod,
    client: BackgroundClient,
    role: str = "daemon",
    deadline_s: float = HELD_NAR_DEADLINE_S,
) -> str | None:
    """SIGKILL `role` once the proxy is actively holding a narinfo request
    (`hold_narinfo=1`), and return the held request path (or None if the client
    exited first or nothing was held before the deadline)."""
    deadline = time.monotonic() + deadline_s
    while time.monotonic() < deadline:
        held_path = pod.proxy_held_narinfo()
        if held_path is not None:
            pod.kill(role)
            return held_path
        if not client.running():
            print("  client exited before the proxy held any narinfo", flush=True)
            return None
        time.sleep(0.02)
    return None


def _wait_for_proxy_record(
    pod: Pod, kind: str, needle: str, deadline_s: float = 180.0
) -> bool:
    """Block until a proxy log record of `kind` whose path contains `needle`
    appears (logged on completion). This is the observable trigger for the
    kill-between-narinfo-and-NAR case: the narinfo record appearing means the
    client has (just) received the narinfo."""
    deadline = time.time() + deadline_s
    while time.time() < deadline:
        for record in pod.proxy_log():
            if record.get("kind") == kind and needle in record.get("path", ""):
                return True
        time.sleep(0.02)
    return False


def _expect_exact_proxy_fault_count(
    pod: Pod,
    fault: str,
    expected: int,
    expect,
    assertion: str,
    *,
    deadline_s: float = 60.0,
) -> None:
    """Wait for completed proxy handlers, then require one exact fault count.

    A daemon header timeout can return 502 before testproxy's delayed handler
    appends its completion record. Polling observable activity and then the
    ground-truth log is readiness synchronization. Zero activity means every
    started handler has appended its record, so the exact final count rejects
    both missing and duplicated upstream attempts.
    """
    deadline = time.monotonic() + deadline_s
    in_flight = -1
    records = []
    while True:
        in_flight = pod.proxy_in_flight()
        records = [record for record in pod.proxy_log() if record.get("fault") == fault]
        if (
            in_flight == 0 and len(records) == expected
        ) or time.monotonic() >= deadline:
            break
        time.sleep(0.02)
    expect(
        in_flight == 0 and len(records) == expected,
        assertion,
        f"fault={fault!r} expected={expected} observed={len(records)} "
        f"in_flight={in_flight} "
        f"records={[(r.get('kind'), r.get('path'), r.get('status')) for r in records]}",
    )


def _section(stdout: str, name: str) -> str | None:
    """Extract a `===NAME_BEGIN=== ... ===NAME_END===` block from client output."""
    begin_marker = f"==={name}_BEGIN==="
    end_marker = f"==={name}_END==="
    begin = stdout.find(begin_marker)
    end = stdout.find(end_marker)
    if begin == -1 or end == -1:
        return None
    return stdout[begin + len(begin_marker) : end].strip()


def _rc_in_section(stdout: str, name: str, rc_key: str) -> int | None:
    section = _section(stdout, name)
    if section is None:
        return None
    for line in section.splitlines():
        if line.startswith(f"{rc_key}="):
            with contextlib.suppress(ValueError):
                return int(line.split("=", 1)[1])
    return None


def _looks_like_http_response(data: bytes) -> bool:
    """True iff `data` begins a valid HTTP response. The keep-alive desync oracle
    (AC#4) is exactly `not this` on the SECOND response: if a reused connection
    ever handed back NAR-tail bytes as the next 'response', they would NOT start
    with `HTTP/`. Defined as a function so the bite can exercise it directly."""
    return data.startswith(b"HTTP/")


def _raw_read_response(
    sock: socket.socket, timeout: float = HTTP_HANG_GUARD_S
) -> tuple[bytes, bytes, bool]:
    """Read one HTTP/1.1 response from a raw socket. Returns
    (head_bytes, body_bytes, closed). Handles a SHORT body (fewer bytes than
    Content-Length, then the peer closes) - which is the truncation case - by
    returning what arrived and closed=True. Does not assume keep-alive framing."""
    sock.settimeout(timeout)
    buf = b""
    # Read until end of headers.
    while b"\r\n\r\n" not in buf:
        try:
            chunk = sock.recv(4096)
        except (TimeoutError, socket.timeout, OSError):
            return buf, b"", True
        if not chunk:
            return buf, b"", True
        buf += chunk
    head, _, rest = buf.partition(b"\r\n\r\n")
    content_length = None
    for line in head.split(b"\r\n"):
        if line.lower().startswith(b"content-length:"):
            with contextlib.suppress(ValueError):
                content_length = int(line.split(b":", 1)[1].strip())
    body = rest
    closed = False
    if content_length is not None:
        while len(body) < content_length:
            try:
                chunk = sock.recv(4096)
            except (TimeoutError, socket.timeout, OSError):
                closed = True
                break
            if not chunk:
                closed = True  # peer closed before Content-Length: truncated
                break
            body += chunk
    return head, body, closed


# ---- scenario context + reporting ------------------------------------------


@dataclass
class Check:
    ok: bool
    name: str
    detail: str = ""


@dataclass
class Ctx:
    podman: str
    image: str
    fixtures: Fixtures
    scratch: Path

    def substituter_daemon_only(self) -> str:
        return f"http://127.0.0.1:{DAEMON_PORT}?priority=10"

    def substituter_daemon_and_fallback(self) -> str:
        # daemon preferred (priority 10), testproxy the explicit direct fallback
        # (priority 50) - S2 needs a real fallback target (AC#2).
        return (
            f"http://127.0.0.1:{DAEMON_PORT}?priority=10 "
            f"http://127.0.0.1:{PROXY_PORT}?priority=50"
        )

    def substituter_origin_only(self) -> str:
        return f"http://127.0.0.1:{ORIGIN_PORT}"


Expect = "callable expecting (ok, name, detail='')"


def make_expect(checks: list[Check]):
    def expect(ok: bool, name: str, detail: str = "") -> bool:
        checks.append(Check(bool(ok), name, detail))
        return bool(ok)

    return expect


# ---- scenarios -------------------------------------------------------------
#
# Each scenario is `fn(ctx, expect)`; it appends Checks. A scenario passes iff
# all its checks pass. Registered in SCENARIOS below.


def scenario_topology(ctx: Ctx, expect) -> None:
    """AC#2: nix.conf topology is pinnable - the daemon advertises a preferred
    priority (< 40) and WantMassQuery, so Nix orders it ahead of a real cache.
    """
    with Pod(ctx, "topology", ctx.fixtures.cache, with_daemon=True, expect=expect):
        status, body = http_get(f"http://127.0.0.1:{HOST_DAEMON}/nix-cache-info")
        text = body.decode()
        fields = dict(line.split(": ", 1) for line in text.splitlines() if ": " in line)
        priority = int(fields.get("Priority", "999"))
        expect(status == 200, "daemon serves nix-cache-info", f"status={status}")
        expect(
            priority < 40,
            "daemon advertises Priority < 40 (ordered ahead of cache.nixos.org)",
            f"Priority={priority}",
        )
        expect(
            fields.get("WantMassQuery") == "1",
            "daemon advertises WantMassQuery: 1",
            f"got {fields.get('WantMassQuery')!r}",
        )


def scenario_s1_byte_and_counts(ctx: Ctx, expect) -> None:
    """AC#1: S1 byte oracle + exact per-layer request counts through the chain.

    Cold: every NAR is fetched upstream exactly once. Warm repeat (fresh client,
    proxy COUNTERS reset but its disk cache kept): 0 upstream NAR hits paired
    with a nonzero received count - the oracle-pairing rule made concrete.
    """
    fixtures = ctx.fixtures
    targets = [fixtures.store_path(a) for a in ALL_ATTRS]
    with Pod(ctx, "s1", fixtures.cache, with_daemon=True, expect=expect) as pod:
        # -- cold --
        pod.proxy_reset()
        cold = pod.client_run(
            targets, ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            cold.exit_code == 0,
            "cold: realise through daemon succeeds",
            cold.stderr[-400:],
        )

        # Byte oracle: NarHash reported by the client == the signed manifest
        # hash for EVERY path. NarHash IS sha256 of `nix-store --dump`, so
        # equality is the bit-for-bit identity S1 requires.
        for attr in ALL_ATTRS:
            store_path = fixtures.store_path(attr)
            got = cold.narhash(store_path)
            expect(
                got == fixtures.nar_hash(attr),
                f"S1 byte oracle: {attr} NarHash matches signed upstream",
                f"got={got} want={fixtures.nar_hash(attr)}",
            )

        stats = pod.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        nar_rx = stats["received"].get("nar", 0)
        expect(
            nar_up == len(ALL_ATTRS),
            "cold count: exactly one upstream NAR fetch per payload",
            f"upstream nar={nar_up} want={len(ALL_ATTRS)}",
        )
        expect(
            nar_rx == len(ALL_ATTRS),
            "cold count: exactly one NAR served per payload (all misses)",
            f"received nar={nar_rx}",
        )

        # -- warm repeat: reset COUNTERS only (disk cache kept), fresh client --
        pod.proxy_reset()
        warm = pod.client_run(
            targets, ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            warm.exit_code == 0,
            "warm: realise through daemon succeeds",
            warm.stderr[-400:],
        )
        wstats = pod.proxy_stats()
        w_up = wstats["upstream"].get("nar", 0)
        w_rx = wstats["received"].get("nar", 0)
        expect(
            w_up == 0 and w_rx > 0,
            "warm count: 0 upstream NAR hits PAIRED with nonzero received (cache layer)",
            f"upstream nar={w_up} received nar={w_rx}",
        )


def scenario_s2_fallback(ctx: Ctx, expect) -> None:
    """AC#2: with the daemon absent, the build still succeeds via the explicit
    direct fallback, and the fallback ACTUALLY SERVED the bytes (request counts,
    not merely exit 0)."""
    fixtures = ctx.fixtures
    targets = [fixtures.store_path(a) for a in ALL_ATTRS]
    with Pod(ctx, "s2", fixtures.cache, with_daemon=False, expect=expect) as pod:
        # Sanity: the preferred substituter really is down.
        expect(not daemon_reachable(), "S2 precondition: daemon is not running", "")

        pod.proxy_reset()
        result = pod.client_run(
            targets, ctx.substituter_daemon_and_fallback(), fixtures.public_key
        )
        expect(
            result.exit_code == 0,
            "S2: build succeeds via fallback despite daemon down",
            result.stderr[-500:],
        )
        stats = pod.proxy_stats()
        rx = stats["received"].get("nar", 0)
        expect(
            rx == len(ALL_ATTRS),
            "S2: the fallback (testproxy) actually served the NAR bytes",
            f"received nar={rx} want={len(ALL_ATTRS)}",
        )
        # Byte oracle still holds on the fallback path.
        for attr in ALL_ATTRS:
            got = result.narhash(fixtures.store_path(attr))
            expect(
                got == fixtures.nar_hash(attr),
                f"S2 byte oracle: {attr} NarHash matches upstream via fallback",
                f"got={got}",
            )


def _tamper_scenario(ctx: Ctx, expect, kind: str, needle: str) -> None:
    fixtures = ctx.fixtures
    scratch = ctx.scratch / f"tamper-{kind}"
    if scratch.exists():
        shutil.rmtree(scratch)
    cache = build_tamper_tree(fixtures, scratch, kind)
    app_path = fixtures.store_path("app")
    with Pod(ctx, f"tamper-{kind}", cache, with_daemon=False, expect=expect) as pod:
        # Caller passes the FOREIGN key to prove the daemon ignores it.
        _n, _p, _s, foreign_pub = fx.keypair(
            fx.FOREIGN_SEED_PHRASE, fx.FOREIGN_KEY_NAME
        )
        result = pod.client_daemon_run(
            target=app_path,
            substituters=ctx.substituter_origin_only(),
            sys_keys=fixtures.public_key,
            caller_keys=foreign_pub,
        )
        expect(
            result.exit_code != 0,
            f"AC#3 [{kind}]: nix-daemon REJECTS the tampered path",
            f"exit={result.exit_code}",
        )
        expect(
            needle in result.stderr,
            f"AC#3 [{kind}]: rejection reason is {needle!r}",
            f"stderr tail: {result.stderr[-500:]}",
        )


# The DAEMON-side enforcement message differs from Nix's direct-store mode
# (check-fixtures.py). In direct mode the client says "lacks a signature by a
# trusted key"; substituting THROUGH nix-daemon, the untrusted caller's keys are
# ignored and the rejection reads "not signed by any of the keys in
# 'trusted-public-keys'" (empirically observed here - this IS the different proof
# AC#3 asks for, not a repeat of the direct-mode string).
SIG_REJECT_NEEDLE = "not signed by any of the keys in 'trusted-public-keys'"
# Content-integrity rejection: sig is valid (re-signed by the trusted test key),
# so only the NAR's actual hash can catch it.
HASH_REJECT_NEEDLE = "hash mismatch importing path"


def scenario_tamper_corrupt_sig(ctx: Ctx, expect) -> None:
    _tamper_scenario(ctx, expect, "corrupt-sig", SIG_REJECT_NEEDLE)


def scenario_tamper_foreign_key(ctx: Ctx, expect) -> None:
    _tamper_scenario(ctx, expect, "foreign-key", SIG_REJECT_NEEDLE)


def scenario_tamper_narhash(ctx: Ctx, expect) -> None:
    _tamper_scenario(ctx, expect, "narhash", HASH_REJECT_NEEDLE)


def scenario_daemon_positive_control(ctx: Ctx, expect) -> None:
    """Positive control for the three AC#3 daemon-path rejections: a PRISTINE
    `app` (refs `lib`) imports SUCCESSFULLY through the nix-daemon path as the
    untrusted uid 1000. Without this, the rejections could be passing because
    the client/daemon path is simply broken (wrong socket, unresolved user,
    dead substituter) rather than because of the tampering. The caller still
    passes the foreign key, which the daemon still ignores - it accepts here
    because the narinfo is validly signed by the trusted test key.
    """
    fixtures = ctx.fixtures
    app = fixtures.store_path("app")
    with Pod(
        ctx, "daemon-pos", fixtures.cache, with_daemon=False, expect=expect
    ) as pod:
        _n, _p, _s, foreign_pub = fx.keypair(
            fx.FOREIGN_SEED_PHRASE, fx.FOREIGN_KEY_NAME
        )
        result = pod.client_daemon_run(
            target=app,
            substituters=ctx.substituter_origin_only(),
            sys_keys=fixtures.public_key,
            caller_keys=foreign_pub,
        )
        expect(
            result.exit_code == 0,
            "daemon-path positive control: a pristine app imports as the untrusted user",
            f"exit={result.exit_code} stderr={result.stderr[-400:]}",
        )


def scenario_corrupt_nar(ctx: Ctx, expect) -> None:
    """AC#3 / TESTING.md prove-the-check-bites: the HASH gate catches NAR
    CONTENT corruption. Serves `lib` with a pristine, validly signed narinfo but
    a NAR whose content bytes are corrupted (a mid-payload flip that survives
    framing) - so the signature passes and only the content hash can catch it.
    Check the daemon verifier and Nix independently.
    Distinct from tamper-narhash (which mutates the
    narinfo): here the narinfo is untouched and the BYTES are wrong.
    """
    fixtures = ctx.fixtures
    scratch = ctx.scratch / "corrupt-nar"
    if scratch.exists():
        shutil.rmtree(scratch)
    cache = build_corrupt_nar_tree(fixtures, scratch)
    lib = fixtures.store_path("lib")
    with Pod(ctx, "corrupt-nar", cache, with_daemon=True, expect=expect) as pod:
        result = pod.client_run(
            [lib], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            result.exit_code != 0,
            "corrupt-NAR: build FAILS (corruption is never silently accepted)",
            f"exit={result.exit_code}",
        )
        expect(
            result.narhash(lib) is None,
            "corrupt-NAR: the corrupt path was NOT imported into the store",
            "",
        )
        # The daemon withholds the last chunk on mismatch. Nix only sees
        # an incomplete transfer, which by itself cannot prove the cause.
        expect(
            "daemon: raw NAR: content hash mismatch" in pod.logs("daemon"),
            "corrupt-NAR: daemon rejects the body on its content hash",
            f"stderr tail: {result.stderr[-400:]}",
        )
        direct = pod.client_run(
            [lib], ctx.substituter_origin_only(), fixtures.public_key
        )
        expect(
            direct.exit_code != 0
            and direct.narhash(lib) is None
            and HASH_REJECT_NEEDLE in direct.stderr,
            "corrupt-NAR: Nix independently rejects the same bytes on hash mismatch",
            f"stderr tail: {direct.stderr[-400:]}",
        )


def scenario_absent_404(ctx: Ctx, expect) -> None:
    """AC#3 404-fidelity: an absent path -> 404 AT THE DAEMON (not turned into a
    502), the build proceeds (a sibling present path is still served), and the
    substituter is NOT marked failed.

    The oracle observes the DAEMON's own HTTP response - the boundary the
    property is about. The earlier version inspected the testproxy log, which is
    the wrong boundary: a daemon regression turning upstream 404 into 502 leaves
    the upstream log identical and would have passed. Here we query the daemon
    directly and read its status.
    """
    fixtures = ctx.fixtures
    present = fixtures.store_path("lib")
    absent = "/nix/store/00000000000000000000000000000000-nix-p2p-absent"
    absent_narinfo = fx.narinfo_name(absent)
    present_narinfo = fx.narinfo_name(present)
    with Pod(ctx, "absent", fixtures.cache, with_daemon=True, expect=expect) as pod:
        # Boundary observation: the DAEMON returns 404 for the absent path...
        status_absent, _ = http_get(f"http://127.0.0.1:{HOST_DAEMON}/{absent_narinfo}")
        expect(
            status_absent == 404,
            "404-fidelity: the daemon returns 404 for the absent path (not a 502)",
            f"daemon status={status_absent}",
        )
        # ...and still serves a present narinfo (it was not marked failed).
        status_present, _ = http_get(
            f"http://127.0.0.1:{HOST_DAEMON}/{present_narinfo}"
        )
        expect(
            status_present == 200,
            "404-fidelity: the daemon still serves the present narinfo (200)",
            f"daemon status={status_present}",
        )
        # And the build PROCEEDS: the present sibling still substitutes in a run
        # that also asks for the absent path. Asserted AFTER the 404 checks, so
        # the sibling-served proof cannot pass unless the 404 was truly benign.
        pod.proxy_reset()
        result = pod.client_run(
            [absent, present], ctx.substituter_daemon_only(), fixtures.public_key
        )
        got = result.narhash(present)
        expect(
            got == fixtures.nar_hash("lib"),
            "404-fidelity: the present sibling still substitutes despite the "
            "absent path's 404 (build proceeds, substituter not marked failed)",
            f"got={got} stderr={result.stderr[-300:]}",
        )


# ---- crash suite (task-7): S2 additive invariant under daemon crashes -------
#
# Every scenario asserts fallback ACTUALLY SERVED the bytes (proxy request
# counts / byte oracle), never exit 0 alone. The kill point is chosen by BYTES
# OBSERVED at the proxy or by an OBSERVED proxy log record - never a blind sleep.
# `big` (>=100 MiB, uncompressed) is the kill target: its transfer window is
# wide and its wire bytes equal its NAR bytes.

BIG_ATTR = "big"


def _assert_fallback_served_big(
    pod: Pod, fixtures: Fixtures, expect, label: str
) -> None:
    """Shared oracle: the proxy served at least one FULL `big` NAR (bytes_sent ==
    file_size) to a client - the request-count proof that the fallback truly
    delivered the payload, not merely that the build exited 0."""
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    big_url = fixtures.entry(BIG_ATTR)["url"]
    full = [
        record
        for record in pod.proxy_log()
        if record.get("kind") == "nar"
        and big_url in record.get("path", "")
        and record.get("bytes_sent") == big_size
    ]
    expect(
        len(full) >= 1,
        f"{label}: the fallback ACTUALLY served the full NAR (bytes_sent == file_size)",
        f"full-NAR records={len(full)} want>=1 (file_size={big_size})",
    )


def _wait_for_short_nar(
    pod: Pod, nar_url: str, file_size: int, deadline_s: float = 180.0
) -> tuple[list[dict], list[dict]]:
    """Poll the proxy log until a truncated NAR record (0 < bytes_sent <
    file_size) for `nar_url` appears, or the deadline passes. Returns
    (short_records, all_matching_records). The truncated record trails the kill
    because the proxy keeps draining origin->cache after the client vanished."""
    deadline = time.time() + deadline_s
    nar_records: list[dict] = []
    while time.time() < deadline:
        nar_records = [
            record
            for record in pod.proxy_log()
            if record.get("kind") == "nar" and nar_url in record.get("path", "")
        ]
        short = [r for r in nar_records if 0 < r.get("bytes_sent", 0) < file_size]
        if short:
            return short, nar_records
        time.sleep(0.1)
    return [], nar_records


def scenario_crash_daemon_absent(ctx: Ctx, expect) -> None:
    """AC#1(a): the daemon is ABSENT at nix-daemon store-open. The build must
    still succeed via the explicit direct fallback, which serves the bytes."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    with Pod(
        ctx, "crash-absent", fixtures.cache, with_daemon=False, expect=expect
    ) as pod:
        expect(not daemon_reachable(), "crash(a): daemon is absent at store-open", "")
        pod.proxy_reset()
        result = pod.client_run(
            [big], ctx.substituter_daemon_and_fallback(), fixtures.public_key
        )
        expect(
            result.exit_code == 0,
            "crash(a): build succeeds via fallback with the daemon absent",
            result.stderr[-400:],
        )
        _assert_fallback_served_big(pod, fixtures, expect, "crash(a)")
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "crash(a): byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )


def scenario_crash_kill_mid_nar(ctx: Ctx, expect) -> None:
    """AC#1(b) + AC#3: SIGKILL the daemon at ~50% of the `big` NAR - triggered by
    BYTES OBSERVED at the proxy, not a sleep - then prove (1) a truncated-transfer
    event is visible in the proxy log AND the fallback served the full bytes
    (both, per TESTING.md), and (2) the surviving store is intact by Nix's own
    view with no orphaned tmp/lock residue; the corrupt-path bite shows the
    integrity check goes RED."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    big_url = fixtures.entry(BIG_ATTR)["url"]
    with Pod(
        ctx, "crash-midnar", fixtures.cache, with_daemon=True, expect=expect
    ) as pod:
        pod.proxy_reset()
        # Hold the NAR at half its bytes until the kill has landed: a 110 MiB
        # pod-loopback transfer otherwise completes before an out-of-process
        # kill can land mid-stream, and a throttle only narrows that race (on a
        # loaded CI host the byte poll missed a whole throttled transfer).
        pod.proxy_faults(f"hold_nar_at_bytes={big_size // 2}")
        client = pod.client_run_async(
            [big],
            ctx.substituter_daemon_and_fallback(),
            fixtures.public_key,
            integrity=True,
        )
        observed = _kill_daemon_at_bytes(pod, client, big_size // 2)
        pct = (100 * observed // big_size) if big_size else 0
        pod.proxy_faults("")  # release the held stream; the fallback is not held
        expect(
            observed >= big_size // 2,
            "crash(b): kill fired at >=50% of the NAR by BYTES OBSERVED at the proxy",
            f"observed={observed}/{big_size} ({pct}%)",
        )
        expect(not daemon_reachable(), "crash(b): daemon is gone after the kill", "")
        result = client.wait_result()
        expect(
            result.exit_code == 0,
            "crash(b): build succeeds via fallback despite the mid-NAR kill",
            result.stderr[-600:],
        )
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "crash(b): byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )
        # The truncated-transfer event: the daemon's NAR request to the proxy was
        # cut mid-stream, so its record shows bytes_sent short of file_size. That
        # record is only logged once the proxy finishes draining origin->cache
        # (it keeps caching the correct bytes after the client vanished), which
        # can trail the fallback's completion - so poll for it, bounded.
        short, nar_records = _wait_for_short_nar(pod, big_url, big_size)
        expect(
            len(short) >= 1,
            "crash(b): proxy log shows a truncated-transfer event (bytes_sent < file_size)",
            f"nar records (bytes_sent,status)="
            f"{[(r.get('bytes_sent'), r.get('status')) for r in nar_records]}",
        )
        _assert_fallback_served_big(pod, fixtures, expect, "crash(b)")

        # -- AC#3 post-crash store integrity, from the client's own output --
        clean_rc = _rc_in_section(result.stdout, "VERIFY_CLEAN", "VERIFY_CLEAN_RC")
        corrupt_rc = _rc_in_section(
            result.stdout, "VERIFY_CORRUPT", "VERIFY_CORRUPT_RC"
        )
        orphans = _section(result.stdout, "ORPHANS") or ""
        expect(
            clean_rc == 0,
            "crash(b)/AC#3: nix-store --verify-path passes on the surviving path",
            f"verify-clean rc={clean_rc}",
        )
        expect(
            orphans.strip() == "",
            "crash(b)/AC#3: no orphaned tmp/lock residue in the store after the crash",
            f"orphans={orphans!r}",
        )
        # BITE: the same integrity check MUST go RED once a store byte is flipped.
        expect(
            corrupt_rc is not None and corrupt_rc != 0,
            "crash(b)/AC#3 BITE: verify-path FAILS on an injected corrupt store path",
            f"verify-corrupt rc={corrupt_rc} (expected nonzero)",
        )


def scenario_crash_kill_during_narinfo(ctx: Ctx, expect) -> None:
    """AC#1(c): lose the daemon in the narinfo phase - while its upstream narinfo
    request is held by the testproxy (`hold_narinfo=1`, mirroring
    `hold_nar_at_bytes`), before it ever delivers a complete narinfo and before
    any NAR can start.

    Because the proxy holds the narinfo response open until the kill lands (no
    timed latency window), the kill is deterministic regardless of host load:
    the daemon is provably mid-narinfo when SIGKILLed, serves no NAR, and Nix
    recovers via the fallback substituter."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    with Pod(
        ctx, "crash-narinfo", fixtures.cache, with_daemon=True, expect=expect
    ) as pod:
        pod.proxy_reset()
        # Hold the first narinfo request before any response is written until
        # the daemon kill has landed; no timed latency window to race under load.
        pod.proxy_faults("hold_narinfo=1")
        client = pod.client_run_async(
            [big], ctx.substituter_daemon_and_fallback(), fixtures.public_key
        )
        held_path = _kill_daemon_at_held_narinfo(pod, client)
        pod.proxy_faults("")  # release the held request; fallback is not held
        expect(
            held_path is not None and held_path.endswith(".narinfo"),
            "crash(c): proxy held the daemon's in-flight narinfo request until kill",
            f"held_path={held_path!r}",
        )
        expect(
            not daemon_reachable(),
            "crash(c): daemon killed in the narinfo phase",
            "",
        )
        # The ENFORCED invariant: the daemon served no NAR before dying. Its
        # per-substitution log line (server.rs) is emitted only on a 200 NAR, so
        # its absence proves no NAR was delivered - this is what makes 'lost
        # before the NAR' a real, biting assertion rather than a timing hope.
        daemon_log = pod.logs("daemon")
        expect(
            "daemon: substituted path=/nar/" not in daemon_log,
            "crash(c): the daemon served NO NAR before dying (kill was pre-NAR)",
            f"daemon log tail: {daemon_log[-300:]!r}",
        )
        result = client.wait_result()
        expect(
            result.exit_code == 0,
            "crash(c): build succeeds via fallback despite the narinfo-phase kill",
            result.stderr[-600:],
        )
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "crash(c): byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )
        _assert_fallback_served_big(pod, fixtures, expect, "crash(c)")


def scenario_crash_kill_between_narinfo_and_nar(ctx: Ctx, expect) -> None:
    """AC#1(d) - THE S2 claim: kill the daemon BETWEEN the narinfo 200 and the
    NAR GET. A proxy latency fault on the NAR widens that phase so the kill lands
    before any NAR bytes reach the client; the trigger is the OBSERVED narinfo
    record. The question this answers: after losing the substituter it got the
    narinfo from, does nix recover via the next substituter, or fail? We assert
    recovery (build + fallback served) and REPORT whether nix re-queried the
    fallback's narinfo (an observation, not a pass/fail criterion)."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    big_narinfo = fx.narinfo_name(big)
    with Pod(
        ctx, "crash-between", fixtures.cache, with_daemon=True, expect=expect
    ) as pod:
        pod.proxy_reset()
        pod.proxy_faults("latency_nar_ms=3000")
        client = pod.client_run_async(
            [big], ctx.substituter_daemon_and_fallback(), fixtures.public_key
        )
        saw_narinfo = _wait_for_proxy_record(pod, "narinfo", big_narinfo)
        expect(
            saw_narinfo,
            "crash(d): observed the narinfo served (client has the narinfo)",
            "",
        )
        pod.kill("daemon")
        pod.proxy_faults("")  # clear latency so the fallback path is prompt
        expect(
            not daemon_reachable(),
            "crash(d): daemon killed after narinfo, before NAR",
            "",
        )
        result = client.wait_result()
        expect(
            result.exit_code == 0,
            "crash(d): build recovers via fallback after losing the daemon post-narinfo",
            result.stderr[-600:],
        )
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "crash(d): byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )
        _assert_fallback_served_big(pod, fixtures, expect, "crash(d)")
        # Observation (not asserted): how nix recovered - re-query vs reuse.
        narinfo_count = sum(
            1
            for r in pod.proxy_log()
            if r.get("kind") == "narinfo" and big_narinfo in r.get("path", "")
        )
        recovery = (
            "re-queried fallback narinfo"
            if narinfo_count >= 2
            else "reused daemon narinfo"
        )
        print(
            f"  crash(d) OBSERVATION: nix {recovery} "
            f"(proxy saw {narinfo_count} big.narinfo request(s))"
        )


def scenario_crash_sigstop_stall(ctx: Ctx, expect) -> None:
    """AC#2: SIGSTOP-style stall (cgroup freeze: no RST/FIN). The DAEMON ITSELF is
    FROZEN mid-NAR, so the client's connection to it goes silent. TASK-25 landed a
    daemon body-idle timeout, but it does NOT govern THIS scenario by construction:
    the frozen party is the daemon, and a cgroup-frozen process cannot run its own
    tokio timer - so recovery here still relies entirely on nix's client-side
    `stalled-download-timeout`, which we pin low for a bounded test and MEASURE. (The
    daemon body-idle timeout bounds a DIFFERENT fault - daemon ALIVE, its UPSTREAM
    silent mid-body - which cannot be isolated in this topology because every e2e
    stall point is shared with the fallback route; it is proven at the daemon boundary
    by daemon-core `upstream::streaming_bounds_tests` instead.) The build must still
    complete via fallback within the bound."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    pinned_timeout_s = 8
    bound_s = pinned_timeout_s * 4  # generous upper bound for the pinned test
    with Pod(
        ctx,
        "crash-sigstop",
        fixtures.cache,
        with_daemon=True,
        expect=expect,
        proxy_write_idle_ms=2000,
    ) as pod:
        pod.proxy_reset()
        # Hold the NAR so the freeze lands mid-body (same rationale as crash(b)).
        # Once released, the proxy writes on toward the frozen daemon; its bounded
        # downstream write must detach that egress and finish the single shared
        # cache fill, so the fallback can serve the committed NAR.
        pod.proxy_faults(f"hold_nar_at_bytes={big_size // 4}")
        # `download-attempts 1` is load-bearing (review finding #2): with nix's
        # default of 5, nix would RETRY the frozen daemon several times before
        # failing over, so `elapsed` would be several x the timeout and the bound
        # check below would flake RED on a nix retry policy, not a daemon defect.
        # Pinned to 1, the failover is deterministic: one stall, then fallback.
        extra = (
            f"--option stalled-download-timeout {pinned_timeout_s} "
            "--option connect-timeout 5 "
            "--option download-attempts 1"
        )
        client = pod.client_run_async(
            [big],
            ctx.substituter_daemon_and_fallback(),
            fixtures.public_key,
            extra_options=extra,
        )
        observed = _stall_daemon_at_bytes(pod, client, big_size // 4)
        pod.proxy_faults("")  # release the held stream; the fallback is not held
        expect(
            observed >= big_size // 4,
            "sigstop: daemon frozen mid-NAR by BYTES OBSERVED (no RST/FIN)",
            f"observed={observed}/{big_size}",
        )
        frozen_at = time.time()
        try:
            result = client.wait_result()
        finally:
            pod.unpause("daemon")  # let teardown proceed cleanly
        elapsed = time.time() - frozen_at
        expect(
            result.exit_code == 0,
            "sigstop: build eventually succeeds via fallback despite the frozen daemon",
            result.stderr[-600:],
        )
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "sigstop: byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )
        _assert_fallback_served_big(pod, fixtures, expect, "sigstop")
        expect(
            "downstream write failed" in pod.logs("proxy"),
            "sigstop: fixture detaches stalled egress so shared cache fill can finish",
        )
        expect(
            elapsed <= bound_s,
            f"sigstop: recovered within {bound_s}s of the freeze "
            f"(nix-client-bounded: a cgroup-frozen daemon cannot run its own idle timer)",
            f"measured {elapsed:.1f}s (pinned stalled-download-timeout={pinned_timeout_s}s)",
        )
        print(
            f"  sigstop MEASURED: client returned exit {result.exit_code} after {elapsed:.1f}s; "
            "fixture downstream write-idle bound pinned to 2s; "
            f"nix stalled-download-timeout pinned to {pinned_timeout_s}s "
            "(the frozen DAEMON is nix-bounded here; the daemon body-idle timeout - "
            "TASK-25 - bounds a live daemon whose UPSTREAM stalls, proven in "
            "daemon-core upstream::streaming_bounds_tests)"
        )


def scenario_crash_keepalive_desync(ctx: Ctx, expect) -> None:
    """AC#4: an upstream truncation while the daemon SURVIVES must never let the
    next request on a reused keep-alive connection read NAR-tail-as-narinfo. We
    drive the daemon with a raw HTTP/1.1 client: first prove keep-alive reuse
    really happens (else the test is vacuous), then truncate a NAR mid-body and
    show the reused connection either closes or returns a valid response - never
    leftover NAR bytes. The oracle's discriminator is bite-checked directly."""
    fixtures = ctx.fixtures
    lib_size = _host_nar_size(fixtures, "lib")
    lib_url = fixtures.entry("lib")["url"]  # nar/<hash>.nar
    lib_narinfo = fx.narinfo_name(fixtures.store_path("lib"))  # <hash>.narinfo
    addr = ("127.0.0.1", HOST_DAEMON)
    with Pod(
        ctx, "crash-keepalive", fixtures.cache, with_daemon=True, expect=expect
    ) as pod:
        pod.proxy_reset()

        # (1) Keep-alive reuse really works: two cache-info GETs on one socket.
        with contextlib.closing(
            socket.create_connection(addr, timeout=HTTP_HANG_GUARD_S)
        ) as sock:
            sock.sendall(
                b"GET /nix-cache-info HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                b"Connection: keep-alive\r\n\r\n"
            )
            head1, _body1, _closed1 = _raw_read_response(sock)
            sock.sendall(
                b"GET /nix-cache-info HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                b"Connection: keep-alive\r\n\r\n"
            )
            head2, _body2, _closed2 = _raw_read_response(sock)
        reuse_works = head1.startswith(b"HTTP/1.1 200") and head2.startswith(
            b"HTTP/1.1 200"
        )
        expect(
            reuse_works,
            "keepalive: the daemon reuses a keep-alive connection (test is not vacuous)",
            f"head1={head1[:20]!r} head2={head2[:20]!r}",
        )

        # (2) Truncate the NAR mid-body while the daemon survives, then issue a
        # narinfo GET on the SAME connection. `truncate_pct` (not
        # `connection_reset`) is used deliberately: we need a SHORT BODY under a
        # full Content-Length, which is what can desync framing - a reset would
        # give no response to reuse at all.
        pod.proxy_faults("truncate_pct=50")
        resp2_head = b""
        first_body_len = 0
        with contextlib.closing(
            socket.create_connection(addr, timeout=HTTP_HANG_GUARD_S)
        ) as sock:
            sock.sendall(
                f"GET /{lib_url} HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                "Connection: keep-alive\r\n\r\n".encode()
            )
            _nhead, nbody, _nclosed = _raw_read_response(sock)
            first_body_len = len(nbody)
            with contextlib.suppress(OSError):
                sock.sendall(
                    f"GET /{lib_narinfo} HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                    "Connection: keep-alive\r\n\r\n".encode()
                )
                resp2_head, _rb, _rc = _raw_read_response(sock)
        pod.proxy_faults("")  # clear the fault

        expect(
            0 < first_body_len < lib_size,
            "keepalive: the first NAR was truncated (fault fired, not vacuous)",
            f"first body {first_body_len} of {lib_size}",
        )
        # THE property: the second read is never NAR-tail masquerading as a
        # response. Either the connection closed (empty) or a real HTTP response.
        desync = bool(resp2_head) and not _looks_like_http_response(resp2_head)
        expect(
            not desync,
            "keepalive: reused connection never returns NAR-tail-as-narinfo "
            "(closed, or a valid HTTP response)",
            f"second-response head={resp2_head[:40]!r}",
        )

        # BITE: the discriminator MUST reject NAR bytes and accept a real
        # response - otherwise the check above could pass on anything.
        nar_magic = b"\x0d\x00\x00\x00\x00\x00\x00\x00nix-archive-1"
        expect(
            (not _looks_like_http_response(nar_magic))
            and _looks_like_http_response(b"HTTP/1.1 200 OK\r\n"),
            "keepalive BITE: the desync discriminator flags NAR-tail and accepts HTTP",
            "",
        )


# ---- long-chain suite (task-11): depth-3 proxy composition ------------------
#
# Topology: client -> daemon-1 -> daemon-2 -> daemon-3 -> testproxy -> origin.
# The client's ONLY preferred substituter is daemon-1 (chain head) and each
# daemon's ONLY upstream is the next hop, so the testproxy receiving a request
# at all proves the whole chain carried it (the boundary oracle for "no hop
# skipped"). Byte identity is read at the CLIENT; request counts at the
# TESTPROXY - never a daemon's self-narration (per-hop daemon logs are used only
# as corroboration, anchored on the boundary count).

CHAIN_DEPTH = 3

# Per-hop added-latency bound, FIXED BEFORE IMPLEMENTATION (AC#2). On pod
# loopback a transparent-passthrough hop adds sub-millisecond forwarding, so
# 50 ms is a generous ceiling - but as an ABSOLUTE wall clock it is a clock the
# harness does not own under fanned-out CI (a loaded host moves the medians).
# It is therefore used only as the FLOOR of a load-relative bound: the ceiling
# is the same-run single-hop baseline itself (see the AC#2 check below). This
# number stays a contract: change it ONLY by a recorded review note, never
# post-hoc to fit a measurement (task-11 AC#2).
PER_HOP_LATENCY_BOUND_MS = 50.0

# Fraction of the INJECTED upstream delay that one extra hop may add to the
# client-visible time under that delay (the AC#2 non-multiplication gap
# check). Derived from the injected value, not the host's wall clock: host
# load jitters the medians by milliseconds, a multiplying hop adds whole
# delays, and 25% of the injected delay per hop sits far from both.
PER_HOP_DELAY_GAP_FRACTION = 0.25


def _time_get_paired_median_ms(
    url_a: str, url_b: str, samples: int, *, warm: int = 1, timeout: float = 60.0
) -> tuple[tuple[float, float], tuple[int, int]]:
    """Medians (ms) of `samples` GETs of `url_a` and `url_b`, measured
    INTERLEAVED (a, b, a, b, ...) after `warm` warm-up pairs, so a first-fetch
    origin miss / TCP warmup does not skew the medians. Returns
    ((median_a_ms, median_b_ms), (status_a, status_b)).

    Interleaving is the load-robustness point: two SEPARATE measurement windows
    let a host-load ramp land between them and masquerade as a latency delta of
    the thing being measured. Interleaved samples share one load window, so
    drift moves both series together and their DIFFERENCE stays a measurement
    of the path, not of the scheduler. Median (not mean) so a single scheduler
    hiccup does not move either number."""
    status_a = status_b = 0
    for _ in range(warm):
        status_a, _ = http_get(url_a, timeout=timeout)
        status_b, _ = http_get(url_b, timeout=timeout)
    timings_a: list[float] = []
    timings_b: list[float] = []
    for _ in range(samples):
        start = time.perf_counter()
        status_a, _ = http_get(url_a, timeout=timeout)
        timings_a.append((time.perf_counter() - start) * 1000.0)
        start = time.perf_counter()
        status_b, _ = http_get(url_b, timeout=timeout)
        timings_b.append((time.perf_counter() - start) * 1000.0)
    return (
        (statistics.median(timings_a), statistics.median(timings_b)),
        (status_a, status_b),
    )


def _latency_scales_with_depth(
    t_shallow_ms: float,
    t_deep_ms: float,
    shallow_hops: int,
    deep_hops: int,
    rel_tol: float = 0.25,
) -> bool:
    """True iff the deep-chain time looks like the shallow time SCALED by the
    hop-count ratio - the signature of a per-hop MULTIPLYING timeout. The
    correct (streamed/additive) model gives t_deep ~= t_shallow + small; a
    multiplying model gives t_deep ~= t_shallow * (deep_hops/shallow_hops). A
    pure function so the AC#2 bite exercises it directly on a synthetic
    multiplied sample, without building a broken daemon."""
    if t_shallow_ms <= 0 or shallow_hops <= 0:
        return False
    expected_if_multiplying = t_shallow_ms * (deep_hops / shallow_hops)
    return t_deep_ms >= expected_if_multiplying * (1.0 - rel_tol)


def scenario_chain_s1_and_counts(ctx: Ctx, expect) -> None:
    """AC#1: depth-3 chain - S1 byte identity + exact per-hop request counts.
    The `app` closure refs `lib`, so ONE realise exercises BOTH compression
    encodings (app=xz, lib=none) through all three hops."""
    fixtures = ctx.fixtures
    payload_attrs = ["app", "lib"]  # xz + none, one closure (app refs lib)
    # Name BOTH paths as realise targets: `app` alone pulls `lib` through its
    # closure, but the client script only collects `nix path-info` for the paths
    # it is handed, so the S1 byte oracle needs `lib` named to read its NarHash.
    targets = [fixtures.store_path(attr) for attr in payload_attrs]
    with Pod(
        ctx,
        "chain-s1",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_extra_args=("--diagnostics",),  # Match exact per-hop NAR paths.
        daemon_chain=CHAIN_DEPTH,
    ) as pod:
        pod.proxy_reset()
        cold = pod.client_run(
            targets, ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            cold.exit_code == 0,
            f"chain(depth-{CHAIN_DEPTH}): realise app closure through the chain succeeds",
            cold.stderr[-400:],
        )
        # S1 byte oracle at the CLIENT boundary, both compression encodings.
        for attr in payload_attrs:
            store_path = fixtures.store_path(attr)
            got = cold.narhash(store_path)
            comp = fixtures.entry(attr).get("compression", "?")
            expect(
                got == fixtures.nar_hash(attr),
                f"chain S1 byte oracle [{attr}/{comp}]: NarHash matches signed "
                f"manifest through {CHAIN_DEPTH} hops",
                f"got={got} want={fixtures.nar_hash(attr)}",
            )
        # Per-hop request counts, BOUNDARY oracle: the testproxy saw exactly one
        # upstream NAR fetch and served exactly one NAR per payload. A hop that
        # double-counted pushes these > len; a skipped hop severs the only route
        # to the testproxy, so the realise above would have failed.
        stats = pod.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        nar_rx = stats["received"].get("nar", 0)
        expect(
            nar_up == len(payload_attrs),
            "chain count (boundary): testproxy saw exactly one upstream NAR "
            "fetch per payload (no multiplication across hops)",
            f"upstream nar={nar_up} want={len(payload_attrs)}",
        )
        expect(
            nar_rx == len(payload_attrs),
            "chain count (boundary): testproxy served exactly one NAR per payload",
            f"received nar={nar_rx}",
        )
        # Per-hop corroboration: each daemon served each payload NAR exactly once
        # (localizes a skip/double-count to a hop; anchored on the boundary count
        # above, not a substitute for it).
        for idx in range(1, CHAIN_DEPTH + 1):
            log = pod.logs(f"daemon-{idx}")
            for attr in payload_attrs:
                url = fixtures.entry(attr)["url"]
                count = log.count(url)
                expect(
                    count == 1,
                    f"chain per-hop count: daemon-{idx} served {attr} NAR exactly once",
                    f"count={count}",
                )


def scenario_chain_corrupt_bite(ctx: Ctx, expect) -> None:
    """AC#1 BITE: prove the depth-3 S1 oracle catches a corrupted byte AT DEPTH.
    Serves `lib` with a pristine, validly-signed narinfo but a mid-payload
    corrupt NAR (the corrupt-nar fault at the origin) through all three hops -
    the build must FAIL with a content-hash error, never accept corruption
    because it crossed extra hops."""
    fixtures = ctx.fixtures
    scratch = ctx.scratch / "chain-corrupt-nar"
    if scratch.exists():
        shutil.rmtree(scratch)
    cache = build_corrupt_nar_tree(fixtures, scratch)
    lib = fixtures.store_path("lib")
    with Pod(
        ctx,
        "chain-corrupt",
        cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
    ) as pod:
        result = pod.client_run(
            [lib], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            result.exit_code != 0,
            f"chain S1 BITE: corrupt NAR FAILS the build through {CHAIN_DEPTH} "
            "hops (corruption never accepted at depth)",
            f"exit={result.exit_code}",
        )
        expect(
            result.narhash(lib) is None,
            "chain S1 BITE: the corrupt path was NOT imported at depth",
            "",
        )
        expect(
            "daemon: raw NAR: content hash mismatch"
            in pod.logs(f"daemon-{CHAIN_DEPTH}"),
            "chain S1 BITE: the origin-facing daemon detects the content hash mismatch",
            f"stderr tail: {result.stderr[-400:]}",
        )


def scenario_chain_absent_404(ctx: Ctx, expect) -> None:
    """AC#1 404-fidelity AT DEPTH: an absent path 404s cleanly through all three
    hops (never a 502 at any hop), the present sibling still serves, and the
    build proceeds. Observed at the chain HEAD's own HTTP response - the
    boundary the property is about."""
    fixtures = ctx.fixtures
    present = fixtures.store_path("lib")
    absent = "/nix/store/00000000000000000000000000000000-nix-p2p-absent"
    absent_narinfo = fx.narinfo_name(absent)
    present_narinfo = fx.narinfo_name(present)
    head = HOST_DAEMON  # daemon-1 (chain head) host port
    with Pod(
        ctx,
        "chain-absent",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
    ) as pod:
        status_absent, _ = http_get(f"http://127.0.0.1:{head}/{absent_narinfo}")
        expect(
            status_absent == 404,
            f"chain 404-fidelity: chain head returns 404 for the absent path "
            f"through {CHAIN_DEPTH} hops (not a 502)",
            f"status={status_absent}",
        )
        status_present, _ = http_get(f"http://127.0.0.1:{head}/{present_narinfo}")
        expect(
            status_present == 200,
            "chain 404-fidelity: chain head still serves the present narinfo (200)",
            f"status={status_present}",
        )
        pod.proxy_reset()
        result = pod.client_run(
            [absent, present], ctx.substituter_daemon_only(), fixtures.public_key
        )
        got = result.narhash(present)
        expect(
            got == fixtures.nar_hash("lib"),
            "chain 404-fidelity: present sibling still substitutes at depth "
            "(build proceeds, chain head not marked failed)",
            f"got={got} stderr={result.stderr[-300:]}",
        )


def scenario_chain_timeout_invariant(ctx: Ctx, expect) -> None:
    """AC#2: client-visible latency at depth 3 must NOT scale with depth.
    Measured on ONE pod by entering the SAME chain at different hops - daemon-N
    (1 hop, shallow) vs daemon-1 (CHAIN_DEPTH hops, deep) - which holds
    origin/proxy/host noise constant and isolates the added daemon hops. The two
    entry points are sampled INTERLEAVED (one load window) and every bound is
    either relative to a same-run baseline or derived from the INJECTED delay -
    never an absolute wall-clock millisecond count, which under fanned-out CI is
    a clock the harness does not own (task-355.2).

    Two assertions, per the AC:
      (1) added latency stays under the same-run single-hop baseline (floored
          at the pre-registered 50 ms/hop contract): a hop costs less than ONE
          full baseline round trip, not less than N host-milliseconds;
      (2) total timeout does not multiply per hop: under a FIXED delay injected
          ONCE at the testproxy, the deep-chain time stays ~= the shallow time
          (both ~= the delay), NOT depth x the delay, and the deep-vs-shallow
          gap stays under a FRACTION of the injected delay per hop."""
    fixtures = ctx.fixtures
    present_narinfo = fx.narinfo_name(fixtures.store_path("lib"))
    with Pod(
        ctx,
        "chain-timeout",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
        daemon_extra_args=("--no-narinfo-cache",),
    ) as pod:
        shallow_url = (
            f"http://127.0.0.1:{pod.daemon_host_port(CHAIN_DEPTH)}/{present_narinfo}"
        )
        deep_url = f"http://127.0.0.1:{pod.daemon_host_port(1)}/{present_narinfo}"

        # (1) No-fault per-hop added latency (median of many small narinfo GETs).
        # WEAK GUARD by design: on pod loopback there is no real latency to
        # multiply, so this delta is sub-millisecond noise (it can even go
        # negative) and passes almost regardless of the design. It is a coarse
        # regression tripwire; the REAL non-multiplication oracle is part (2)
        # plus the synthetic BITE below, where a fixed delay makes the two
        # entry points diverge only if a hop re-incurs it.
        (t_shallow, t_deep), (shallow_status, deep_status) = _time_get_paired_median_ms(
            shallow_url, deep_url, samples=25
        )
        expect(
            shallow_status == 200 and deep_status == 200,
            "chain timeout: narinfo probes served 200 at both entry points",
            f"shallow={shallow_status} deep={deep_status}",
        )
        extra_hops = CHAIN_DEPTH - 1
        per_hop = (t_deep - t_shallow) / extra_hops
        # WHAT THIS PROVES: an added hop costs less than ONE full single-hop
        # baseline round trip. The bound is the same-run shallow measurement
        # itself (floored at the pre-registered PER_HOP_LATENCY_BOUND_MS), so CI
        # load that inflates the baseline inflates the bound with it instead of
        # failing a healthy run - while a hop that adds a real cost of its own
        # (an extra fetch, an artificial wait) still crosses it.
        per_hop_bound = max(PER_HOP_LATENCY_BOUND_MS, t_shallow)
        expect(
            per_hop < per_hop_bound,
            "chain AC#2: per-hop added latency stays under the same-run "
            "single-hop baseline (50 ms pre-registered floor)",
            f"per_hop={per_hop:.2f} ms (deep={t_deep:.2f} shallow={t_shallow:.2f}, "
            f"{extra_hops} extra hops, bound={per_hop_bound:.2f} ms)",
        )
        print(
            f"  chain AC#2 MEASURED (no fault): shallow(1 hop)={t_shallow:.2f}ms "
            f"deep({CHAIN_DEPTH} hops)={t_deep:.2f}ms -> {per_hop:.2f}ms/hop "
            f"(bound {per_hop_bound:.2f})"
        )

        # (2) Fixed delay injected ONCE at the testproxy. A correct streamed
        # passthrough incurs it once regardless of depth; a per-hop multiplying
        # design would incur it at every hop.
        #
        # The delay is kept WELL BELOW the daemon's default 15000ms header budget
        # (`daemon_core::HEADER_TIMEOUT_MS`). TASK-33 replaced the wave-1
        # FIXED per-hop timeout with a COMPOSING budget: the entry hop seeds an
        # end-to-end budget from its header_timeout and propagates a shrinking
        # remaining-budget (`x-nix-p2p-hop-budget-ms`) down the chain, so the whole
        # chain shares ONE deadline instead of each hop re-granting a fresh timeout.
        # The inherent serial-chain admission ceiling remains (an upstream of header
        # latency L is served iff L + (depth-1)*per_hop_overhead < budget, the
        # OUTERMOST hop 502ing first); on loopback per_hop_overhead is sub-ms, so the
        # flip is governed by L vs the budget and the depth term is WAN-scale
        # (TASK-35/TASK-111). This oracle stays below the budget to measure the
        # non-multiplication property it names.
        delay_ms = 300
        pod.proxy_reset()
        pod.proxy_faults(f"latency_narinfo_ms={delay_ms}")
        (t_shallow_d, t_deep_d), (shallow_d_status, deep_d_status) = (
            _time_get_paired_median_ms(shallow_url, deep_url, samples=3, warm=0)
        )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "latency-narinfo",
            6,
            expect,
            "chain AC#2 proxy bite: all 3 shallow + 3 deep delayed probes reached the armed fault exactly once",
        )
        # Fail-fast: the whole invariant is vacuous if the delay never registered
        # (a degenerate ~0ms shallow would make the ratio predicate pass on
        # anything). Assert both probes were 200 AND the shallow entry actually
        # incurred most of the injected delay before trusting the ratio.
        expect(
            shallow_d_status == 200 and deep_d_status == 200,
            "chain AC#2: delayed narinfo probes served 200 at both entry points",
            f"shallow={shallow_d_status} deep={deep_d_status}",
        )
        expect(
            t_shallow_d >= 0.5 * delay_ms,
            f"chain AC#2 precondition: the injected {delay_ms}ms delay registered "
            "at the shallow entry (invariant is not vacuous)",
            f"shallow={t_shallow_d:.1f}ms want>={0.5 * delay_ms:.0f}ms",
        )
        multiplies = _latency_scales_with_depth(t_shallow_d, t_deep_d, 1, CHAIN_DEPTH)
        expect(
            not multiplies,
            f"chain AC#2: a fixed {delay_ms}ms upstream delay does NOT multiply "
            f"per hop (deep ~= shallow, not {CHAIN_DEPTH}x)",
            f"shallow={t_shallow_d:.1f}ms deep={t_deep_d:.1f}ms",
        )
        # WHAT THIS PROVES: the delay is incurred once, not once per hop. The
        # gap bound is DERIVED from the injected delay (a fraction of it per
        # extra hop), not an absolute wall clock: host-load jitter on the two
        # medians is milliseconds, while a hop that re-incurs the delay adds
        # whole delay units (~2 x delay here at depth 3).
        gap_bound = extra_hops * delay_ms * PER_HOP_DELAY_GAP_FRACTION
        expect(
            (t_deep_d - t_shallow_d) < gap_bound,
            "chain AC#2: even under the fixed delay the deep-vs-shallow gap stays "
            "under a fraction of the injected delay per hop (the delay is "
            "incurred once, not per hop)",
            f"gap={t_deep_d - t_shallow_d:.1f}ms bound={gap_bound:.0f}ms "
            f"(injected delay {delay_ms}ms, fraction "
            f"{PER_HOP_DELAY_GAP_FRACTION:.2f}/hop)",
        )
        print(
            f"  chain AC#2 MEASURED (fixed {delay_ms}ms delay): "
            f"shallow={t_shallow_d:.1f}ms deep={t_deep_d:.1f}ms "
            f"(a multiplying design would give deep~={delay_ms * CHAIN_DEPTH}ms)"
        )

        # BITE: both non-multiplication predicates MUST flag a synthetic per-hop
        # multiplied sample - else the checks above could pass on anything.
        synthetic_deep = t_shallow_d * CHAIN_DEPTH
        expect(
            _latency_scales_with_depth(t_shallow_d, synthetic_deep, 1, CHAIN_DEPTH)
            and (synthetic_deep - t_shallow_d) >= gap_bound,
            "chain AC#2 BITE: the ratio predicate AND the derived gap bound both "
            "go RED on a synthetic per-hop-multiplied latency sample",
            f"synthetic deep={synthetic_deep:.1f}ms from shallow={t_shallow_d:.1f}ms "
            f"(synthetic gap={synthetic_deep - t_shallow_d:.1f}ms vs bound "
            f"{gap_bound:.0f}ms)",
        )


def scenario_chain_kill_middle_daemon(ctx: Ctx, expect) -> None:
    """AC#3: kill the MIDDLE daemon mid-NAR; the client build still succeeds via
    the explicit direct fallback (not merely the next daemon), and the failure
    mode is visible in the logs. A companion control then proves the recovery is
    REAL: with the middle hop still dead and NO fallback, the chain build FAILS -
    the middle hop is load-bearing, so a skipped hop goes red."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    big_url = fixtures.entry(BIG_ATTR)["url"]
    lib = fixtures.store_path("lib")
    middle = 2  # of a depth-3 chain, daemon-2 is the middle hop
    with Pod(
        ctx,
        "chain-killmid",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
    ) as pod:
        pod.proxy_reset()
        # Hold the NAR so the mid-stream kill lands deterministically (same
        # rationale as task-7 crash(b)).
        pod.proxy_faults(f"hold_nar_at_bytes={big_size // 2}")
        client = pod.client_run_async(
            [big], ctx.substituter_daemon_and_fallback(), fixtures.public_key
        )
        observed = _daemon_action_at_bytes(
            pod, client, big_size // 2, "kill", role=f"daemon-{middle}"
        )
        pct = (100 * observed // big_size) if big_size else 0
        pod.proxy_faults("")  # release the held stream; the fallback is not held
        expect(
            observed >= big_size // 2,
            f"chain AC#3: killed daemon-{middle} (middle) at >=50% of the NAR by "
            "BYTES OBSERVED at the proxy",
            f"observed={observed}/{big_size} ({pct}%)",
        )
        expect(
            not _daemon_reachable_at(middle),
            f"chain AC#3: daemon-{middle} (middle) is gone after the kill",
            "",
        )
        expect(
            _daemon_reachable_at(1),
            "chain AC#3: the chain head (daemon-1) survived - only the middle died",
            "",
        )
        result = client.wait_result()
        expect(
            result.exit_code == 0,
            "chain AC#3: build succeeds via fallback despite the middle-daemon kill",
            result.stderr[-600:],
        )
        got = result.narhash(big)
        expect(
            got == fixtures.nar_hash(BIG_ATTR),
            "chain AC#3: byte oracle - big NarHash matches upstream via fallback",
            f"got={got}",
        )
        _assert_fallback_served_big(pod, fixtures, expect, "chain AC#3")
        # Failure mode visible in logs: the middle-daemon death cut the in-flight
        # transfer, so the proxy log shows a truncated-transfer event.
        short, nar_records = _wait_for_short_nar(pod, big_url, big_size)
        expect(
            len(short) >= 1,
            "chain AC#3: failure mode visible - proxy log shows a truncated-"
            "transfer event (bytes_sent < file_size)",
            f"nar records (bytes_sent,status)="
            f"{[(r.get('bytes_sent'), r.get('status')) for r in nar_records]}",
        )

        # Companion control (recovery is REAL / skip-bite): daemon-2 is still
        # dead. With daemon-1 ONLY (no fallback) a FRESH client cannot deliver -
        # the middle hop is load-bearing, so the build FAILS. This proves the
        # success above came from the fallback, not the chain limping on.
        expect(
            not _daemon_reachable_at(middle),
            "chain AC#3 control: middle daemon still dead for the no-fallback probe",
            "",
        )
        no_fallback = pod.client_run(
            [lib], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            no_fallback.exit_code != 0,
            "chain AC#3 BITE: with the middle hop dead and NO fallback, the chain "
            "build FAILS (middle hop is load-bearing; a skipped hop goes red)",
            f"exit={no_fallback.exit_code}",
        )


def _raw_get(port: int, path: str, timeout: float = HTTP_HANG_GUARD_S) -> dict:
    """Raw HTTP/1.1 GET against a host-published port, returning a dict with
    `status`, `content_length`, `body` (bytes) and `complete` (body length ==
    advertised Content-Length). Raw (not urllib) so a TRUNCATED transfer - the
    body ending short of Content-Length, which urllib raises on - is an
    observation here, not an exception. `status=None` means the peer produced no
    valid HTTP response (a reset)."""
    if not path.startswith("/"):
        path = "/" + path
    try:
        sock = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    except OSError:
        return {"status": None, "content_length": None, "body": b"", "complete": False}
    sock.settimeout(timeout)
    raw = b""
    try:
        sock.sendall(
            f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
            f"Connection: close\r\n\r\n".encode()
        )
        while True:
            chunk = sock.recv(65536)
            if not chunk:
                break
            raw += chunk
    except OSError:
        # A reset mid-exchange: treat what we have as the (possibly empty)
        # response, flagged incomplete below.
        pass
    finally:
        sock.close()

    split = raw.find(b"\r\n\r\n")
    if split < 0:
        return {"status": None, "content_length": None, "body": b"", "complete": False}
    head = raw[:split].decode("latin1")
    lines = head.split("\r\n")
    status = None
    parts = lines[0].split(" ")
    if len(parts) >= 2 and parts[1].isdigit():
        status = int(parts[1])
    content_length = None
    for line in lines[1:]:
        if ":" in line:
            name, _, value = line.partition(":")
            if name.strip().lower() == "content-length" and value.strip().isdigit():
                content_length = int(value.strip())
    body = raw[split + 4 :]
    complete = (content_length is None) or (len(body) == content_length)
    return {
        "status": status,
        "content_length": content_length,
        "body": body,
        "complete": complete,
    }


def _matrix_depth_port(pod: Pod, depth: int) -> int:
    """Host port whose chain-entry traverses exactly `depth` hops. daemon #index
    traverses (CHAIN_DEPTH - index + 1) hops, so depth `d` enters at index
    CHAIN_DEPTH - d + 1: depth 1 = daemon-3 (shallow), depth 3 = daemon-1 (deep)."""
    index = CHAIN_DEPTH - depth + 1
    return pod.daemon_host_port(index)


def scenario_fault_depth_matrix(ctx: Ctx, expect) -> None:
    """AC#1: the FULL fault x depth matrix - each of the 7 testproxy fault modes
    (mode 8 throttle is a crash-window aid, not an adversarial fault, and is
    exercised by the crash suite) injected at the origin boundary and observed at
    chain depths 1, 2 and 3 on ONE depth-3 pod (entering at daemon-3/-2/-1).

    Observed at the RIGHT boundary - the CLIENT view (raw HTTP status/bytes) and
    the testproxy - never daemon self-narration. Each fault's assertion CONTRASTS
    with the fault-off baseline captured first, so a cell that could not tell
    faulted from clean is not a passing cell (oracle-bite by construction)."""
    fixtures = ctx.fixtures
    present_narinfo = fx.narinfo_name(fixtures.store_path("lib"))
    nar_url = fixtures.entry("lib")["url"]
    depths = (1, 2, 3)

    with Pod(
        ctx,
        "fault-matrix",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
        daemon_extra_args=("--no-narinfo-cache",),
    ) as pod:
        ports = {d: _matrix_depth_port(pod, d) for d in depths}

        # -- fault-off baseline (the contrast every cell is measured against) --
        pod.proxy_faults("")
        pod.proxy_reset()

        def _timed_get(port: int, path: str) -> tuple[dict, float]:
            start = time.perf_counter()
            resp = _raw_get(port, path)
            return resp, (time.perf_counter() - start) * 1000.0

        # Median of a few warm fault-off narinfo GETs per depth, so the mode1
        # DELTA below is against a real baseline (not a fixed threshold a slow
        # no-op could clear).
        base_ms = {}
        for d in depths:
            samples = sorted(_timed_get(ports[d], present_narinfo)[1] for _ in range(5))
            base_ms[d] = samples[len(samples) // 2]
        clean_info = {d: _raw_get(ports[d], present_narinfo) for d in depths}
        clean_nar = {d: _raw_get(ports[d], nar_url) for d in depths}
        for d in depths:
            expect(
                clean_info[d]["status"] == 200 and clean_nar[d]["status"] == 200,
                f"matrix baseline depth {d}: narinfo+nar both 200 fault-off",
                f"info={clean_info[d]['status']} nar={clean_nar[d]['status']}",
            )
            expect(
                clean_nar[d]["complete"] and len(clean_nar[d]["body"]) > 0,
                f"matrix baseline depth {d}: NAR is a complete non-empty body",
                f"len={len(clean_nar[d]['body'])} cl={clean_nar[d]['content_length']}",
            )
        clean_nar_bytes = clean_nar[1]["body"]
        clean_info_bytes = clean_info[1]["body"]

        # -- mode 1: added latency (sub-timeout) - tolerated, and ACTUALLY felt --
        # Timing evidence as a real DELTA (codex re-gate #4): fault-on elapsed
        # MINUS the fault-off baseline must recover most of the injected latency.
        # A no-op fault gives ~0 delta and FAILS this cell (not a fixed threshold a
        # slow baseline could clear). Tolerance 0.6x absorbs scheduling jitter.
        injected_ms = 200
        pod.proxy_reset()
        pod.proxy_faults(f"latency_narinfo_ms={injected_ms}")
        for d in depths:
            r, on_ms = _timed_get(ports[d], present_narinfo)
            delta_ms = on_ms - base_ms[d]
            expect(
                r["status"] == 200 and delta_ms >= 0.6 * injected_ms,
                f"matrix mode1 latency depth {d}: served 200 AND the {injected_ms}ms "
                f"injection shows up as a real delta over the fault-off baseline",
                f"status={r['status']} on={on_ms:.0f}ms base={base_ms[d]:.0f}ms "
                f"delta={delta_ms:.0f}ms want>={0.6 * injected_ms:.0f}ms",
            )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "latency-narinfo",
            len(depths),
            expect,
            "matrix mode1 proxy bite: every depth reached the latency fault exactly once",
        )

        # -- mode 2: HTTP 503 - forwarded verbatim (status fidelity) ----------
        pod.proxy_reset()
        pod.proxy_faults("http_error=503&http_error_kind=narinfo")
        for d in depths:
            r = _raw_get(ports[d], present_narinfo)
            expect(
                r["status"] == 503,
                f"matrix mode2 http-503 depth {d}: upstream 503 forwarded verbatim",
                f"status={r['status']}",
            )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "http-error-503",
            len(depths),
            expect,
            "matrix mode2 proxy bite: every depth reached the HTTP 503 fault exactly once",
        )

        # -- mode 3: connection reset - fast, clean 502 to the client ---------
        pod.proxy_reset()
        pod.proxy_faults("connection_reset=narinfo")
        for d in depths:
            r = _raw_get(ports[d], present_narinfo)
            expect(
                r["status"] == 502,
                f"matrix mode3 reset depth {d}: transport reset -> clean 502",
                f"status={r['status']}",
            )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "connection-reset",
            len(depths),
            expect,
            "matrix mode3 proxy bite: every depth reached the reset fault exactly once",
        )

        # The verifier holds the last chunk until the digest matches.
        # With one chunk this can leave zero bytes at the client. Require
        # the full promised length AND proof of each fault at the proxy.
        for mode, setting, fault in (
            (4, "truncate_pct=50", "truncated-nar"),
            (5, "corrupt_nar=1", "corrupt-nar"),
        ):
            pod.proxy_reset()
            pod.proxy_faults(setting)
            for d in depths:
                r = _raw_get(ports[d], nar_url)
                expect(
                    r["status"] == 200
                    and r["content_length"] == len(clean_nar_bytes)
                    and not r["complete"]
                    and len(r["body"]) < len(clean_nar_bytes),
                    f"matrix mode{mode} {fault} depth {d}: incomplete NAR transfer",
                    f"status={r['status']} len={len(r['body'])} "
                    f"declared={r['content_length']} full={len(clean_nar_bytes)}",
                )
            pod.proxy_faults("")
            _expect_exact_proxy_fault_count(
                pod,
                fault,
                len(depths),
                expect,
                f"matrix mode{mode}: one {fault} injection per depth",
            )

        # -- mode 6: wrong/stale narinfo - mutated metadata survives ----------
        pod.proxy_reset()
        pod.proxy_faults("wrong_narinfo=1")
        for d in depths:
            r = _raw_get(ports[d], present_narinfo)
            expect(
                r["status"] == 200 and r["body"] != clean_info_bytes,
                f"matrix mode6 wrong-narinfo depth {d}: mutated narinfo forwarded "
                "verbatim (differs from clean; nix rejects on sig/hash)",
                f"status={r['status']} differs={r['body'] != clean_info_bytes}",
            )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "wrong-narinfo",
            len(depths),
            expect,
            "matrix mode6 proxy bite: every depth reached the wrong-narinfo fault exactly once",
        )

        # -- mode 7: upstream unreachable - fast, clean 502 at every depth ----
        pod.proxy_reset()
        pod.proxy_faults("unreachable=1")
        for d in depths:
            start = time.perf_counter()
            r = _raw_get(ports[d], present_narinfo)
            elapsed_ms = (time.perf_counter() - start) * 1000.0
            expect(
                r["status"] == 502 and elapsed_ms < 5000,
                f"matrix mode7 unreachable depth {d}: fast clean 502 "
                f"({elapsed_ms:.0f}ms < 5000)",
                f"status={r['status']} elapsed={elapsed_ms:.0f}ms",
            )
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "unreachable",
            len(depths),
            expect,
            "matrix mode7 proxy bite: every depth reached the unreachable fault exactly once",
        )


# chain-timeout-boundary: two header budgets T and two upstream latencies L with
# TIGHT < LATE < WIDE. Each 200 leaves at least 900 ms of T for the chain's own
# hops, which host load eats into (see the scenario's MARGINS note). Under 16
# concurrent copies plus a CPU/IO hog on 14 threads the hops took up to 250 ms
# at L=100 and 1750 ms at L=2000.
TIMEOUT_BOUNDARY_TIGHT_MS = 1000
TIMEOUT_BOUNDARY_WIDE_MS = 8000
TIMEOUT_BOUNDARY_EARLY_MS = 100
TIMEOUT_BOUNDARY_LATE_MS = 2000


def scenario_chain_timeout_boundary(ctx: Ctx, expect) -> None:
    """TASK-33: pin the upstream-latency (L) vs end-to-end header BUDGET (T)
    boundary that flips a narinfo GET 200 -> 502 at FULL chain depth, and PROVE it
    MOVES when the budget changes. The daemon's `--header-timeout-ms` seeds the
    chain's shared end-to-end budget (TASK-33 composing budget), so it is the
    controllable lever here.

    HONEST SCOPE (the reopened codex NO-GO lesson - do NOT regress it): this does
    NOT pin a *depth*-dependent boundary, and the composing budget does NOT claim
    to remove the depth term. The entry hop is always the binding constraint at its
    own budget, and on pod loopback the per-hop connect/send overhead is sub-ms, so
    the depth-composition term (L + (depth-1)*overhead) is below the noise floor:
    depth 1 and depth 3 flip TOGETHER at L~=T and cannot be honestly separated
    here. So the asserted CLAIM is only: at FULL chain depth (depth-3 entry, worst
    case) the flip is governed by L vs the budget and moves with the budget. The
    all-depths statuses are PRINTED as an observation (they agree), never asserted
    as a depth boundary. The composing-budget MECHANISM itself (propagation +
    a tighter downstream budget bounding a hop's wait) is unit/integration-pinned
    in daemon-core `upstream::budget_tests`; the raw depth term's real-WAN
    validation is deferred to TASK-35 / TASK-111 (loopback cannot do WAN RTT).

    FALSIFIABILITY (qa N1): the bite is the PAIR, not either assertion alone -
    'L=LATE -> 502 at T=TIGHT' AND 'L=LATE -> 200 at T=WIDE' TOGETHER require the
    flip to depend on T (TIGHT < LATE < WIDE). Either alone could pass on a broken
    daemon (always-502 or always-200).

    MARGINS: a 200 needs L plus every hop's scheduling and forwarding time (three
    daemons, the proxy and the origin) to fit inside T, so each 200 assertion keeps
    a wide gap below T; host load only ever ADDS time, so the 502 assertions are
    safe by construction and need no extra slack. The claim does not depend on
    where in the gap the true flip lies. With 250-300 ms gaps the T-side 200 went
    502 when many e2e jobs shared the CI host. Each probe prints its wall time so a
    failure shows how much of T the chain itself consumed."""
    fixtures = ctx.fixtures
    present_narinfo = fx.narinfo_name(fixtures.store_path("lib"))
    depths = (1, 2, 3)
    deep = CHAIN_DEPTH  # depth-3 entry (daemon-1): worst case, the full chain
    tight_ms, wide_ms = TIMEOUT_BOUNDARY_TIGHT_MS, TIMEOUT_BOUNDARY_WIDE_MS
    early_ms, late_ms = TIMEOUT_BOUNDARY_EARLY_MS, TIMEOUT_BOUNDARY_LATE_MS

    def status_at_depth(pod: Pod, depth: int, latency_ms: int) -> int:
        pod.proxy_reset()
        pod.proxy_faults(f"latency_narinfo_ms={latency_ms}")
        started = time.monotonic()
        st = _raw_get(
            _matrix_depth_port(pod, depth), present_narinfo, timeout=HTTP_HANG_GUARD_S
        )["status"]
        elapsed_ms = int((time.monotonic() - started) * 1000)
        print(f"  TASK-33 probe L={latency_ms}ms depth-{depth}: {st} in {elapsed_ms}ms")
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "latency-narinfo",
            1,
            expect,
            f"timeout boundary proxy bite: the L={latency_ms}ms depth-{depth} probe reached the latency fault exactly once",
        )
        return st

    def observe_all(pod: Pod, latency_ms: int) -> dict:
        pod.proxy_reset()
        pod.proxy_faults(f"latency_narinfo_ms={latency_ms}")
        out = {
            d: _raw_get(
                _matrix_depth_port(pod, d), present_narinfo, timeout=HTTP_HANG_GUARD_S
            )["status"]
            for d in depths
        }
        pod.proxy_faults("")
        _expect_exact_proxy_fault_count(
            pod,
            "latency-narinfo",
            len(depths),
            expect,
            f"timeout boundary observation: L={latency_ms}ms reached the latency fault exactly once at every depth",
        )
        return out

    # Pod A: tight budget. Assert the L-vs-T flip at FULL depth.
    with Pod(
        ctx,
        "timeout-boundary-a",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
        daemon_extra_args=("--no-narinfo-cache", "--header-timeout-ms", str(tight_ms)),
    ) as pod:
        below = status_at_depth(pod, deep, early_ms)  # L < T -> served
        above = status_at_depth(pod, deep, late_ms)  # L > T -> timed out
        expect(
            below == 200,
            f"timeout boundary T={tight_ms} (full depth-3): L={early_ms}ms (<T) serves 200",
            f"status={below}",
        )
        expect(
            above == 502,
            f"timeout boundary T={tight_ms} (full depth-3): L={late_ms}ms (>T) flips to 502",
            f"status={above}",
        )
        print(
            f"  TASK-33 L-vs-T at T={tight_ms}ms: L={early_ms}->{observe_all(pod, early_ms)}; "
            f"L={late_ms}->{observe_all(pod, late_ms)} (all-depths OBSERVATION, loopback: "
            "no depth separation - the honest limit)"
        )

    # Pod B: wide budget. The SAME L that 502'd at the tight budget now serves 200
    # at full depth - the boundary MOVED with the timeout (the bite; falsifiability
    # is this paired with the tight-budget 502 above).
    with Pod(
        ctx,
        "timeout-boundary-b",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_chain=CHAIN_DEPTH,
        daemon_extra_args=("--no-narinfo-cache", "--header-timeout-ms", str(wide_ms)),
    ) as pod:
        moved = status_at_depth(pod, deep, late_ms)  # L < new T -> served again
        expect(
            moved == 200,
            f"TASK-33 BITE (full depth-3): L={late_ms}ms that flipped 502 at T={tight_ms} "
            f"now serves 200 at T={wide_ms} - the 200->502 boundary MOVES with the timeout",
            f"status={moved}",
        )
        print(
            f"  TASK-33 boundary MOVED: L={late_ms} at T={wide_ms} (full depth) -> {moved} "
            f"(was 502 at T={tight_ms})"
        )


# S7 (task-161): the libp2p arm - a real 3-daemon decentralized discover->resolve->
# fetch->serve across containers. The target NAR is `lib` (an ALREADY-RAW upstream
# path), so byte-identity is proven without the compressed->raw narinfo rewrite (a
# libp2p xz target is a documented follow-up). The
# dedicated BOOT node holds NO content, so target bytes can only reach C via a
# DHT-resolved dial to the provider - the F1 load-bearing lever. `app` is the MISS-arm
# decoy the provider seeds while C builds `lib` (which no peer announces).
S7_TARGET = "lib"
S7_DECOY = "app"


def libp2p_store_hash(store_path: str) -> str:
    """The nixbase32 store-hash component (`<hash>` in `/nix/store/<hash>-<name>`) - the
    `<hash>.narinfo` key a provider proves public against and correlates its narinfo to."""
    return store_path.rsplit("/", 1)[-1].split("-", 1)[0]


def _bootstrap_entries(argv: list[str]) -> list[str]:
    """Every value passed to a `--libp2p-bootstrap` flag in argv, in order."""
    entries: list[str] = []
    for i, tok in enumerate(argv):
        if tok == "--libp2p-bootstrap" and i + 1 < len(argv):
            entries.append(argv[i + 1])
    return entries


def _split_bootstrap(entry: str) -> tuple[str, str]:
    """(peer_id, multiaddr) of a `<PeerId>@<multiaddr>` bootstrap entry; any trailing
    `/p2p/<id>` on the multiaddr is stripped so it compares equal to a bare listen addr."""
    peer_id, _, multiaddr = entry.partition("@")
    if "/p2p/" in multiaddr:
        multiaddr = multiaddr.split("/p2p/", 1)[0]
    return peer_id.strip(), multiaddr.strip()


def check_libp2p_no_injection(
    argv: list[str],
    expected_boot_peer: str,
    provider_peer_id: str,
    provider_listen_addrs: set[str],
) -> list[str]:
    """PURE no-injection oracle (AC#9 runtime half). Returns a list of problems; empty
    == clean, non-empty == the oracle BITES.

    STRENGTHENED beyond the original `provider PeerId absent + --libp2p-provider-addr
    absent` pair, which had a bypass: a consumer handed
    `--libp2p-bootstrap <decoy-peerid>@<P's listen multiaddr>` would DIAL P directly
    (daemon-libp2p lib.rs:1215 -> fabric-libp2p swarm.rs:547) and Identify would then
    learn P's REAL id (swarm.rs:645) - so the address-resolution leg LOOKS
    kad-discovered while P's address was actually injected out of band under a decoy id.

    So this also asserts the consumer's `--libp2p-bootstrap` set is EXACTLY the real
    BOOT node, and that NO bootstrap entry resolves to the provider's listen address OR
    PeerId. The check compares against P's KNOWN listen multiaddr(s) + PeerId, not merely
    'absent'."""
    problems: list[str] = []
    joined = " ".join(argv)

    # (kept) the provider's PeerId must not appear ANYWHERE in argv.
    if provider_peer_id and provider_peer_id in joined:
        problems.append(
            f"provider PeerId {provider_peer_id!r} present in consumer argv"
        )

    # (kept) no hand-fed dial address flag.
    if "--libp2p-provider-addr" in argv:
        problems.append(
            "consumer argv contains --libp2p-provider-addr (hand-fed dial address)"
        )

    entries = _bootstrap_entries(argv)
    if not entries:
        problems.append(
            "consumer argv has NO --libp2p-bootstrap (cannot be a kad node at all)"
        )

    for entry in entries:
        pid, addr = _split_bootstrap(entry)
        # STRENGTHENED: the bootstrap set must be EXACTLY the real BOOT node.
        if entry != expected_boot_peer:
            problems.append(
                f"consumer --libp2p-bootstrap {entry!r} is not the sole real BOOT "
                f"node {expected_boot_peer!r}"
            )
        # Explicit provider-injection bites (a clearer failure than the set-mismatch
        # alone, and the load-bearing close of the decoy-PeerId bypass).
        if provider_peer_id and pid == provider_peer_id:
            problems.append(
                f"consumer --libp2p-bootstrap entry {entry!r} resolves to the "
                f"provider's PeerId {pid!r}"
            )
        if addr in provider_listen_addrs:
            problems.append(
                f"consumer --libp2p-bootstrap entry {entry!r} resolves to the "
                f"provider's listen address {addr!r} (out-of-band injection)"
            )
    return problems


def no_injection_self_test() -> int:
    """AC#9 BITE: prove the strengthened no-injection oracle actually FAILS an injected
    provider address. Before/after in one place: a CLEAN consumer argv (bootstraps to
    the real BOOT alone) must pass; the SAME argv with P's listen address added as a
    second bootstrap entry under a DECOY PeerId must BITE; and P's real PeerId as a
    bootstrap entry must BITE. A guard that cannot be shown to fail proves nothing.

    Returns 0 on success (all cases behave), 2 if any case misbehaves."""
    boot = f"{LIBP2P_BOOT_PEER_ID}@/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 2}"
    prov_id = "12D3KooWProviderRealIdAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    prov_listen = f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT + 1}"
    prov_addrs = {prov_listen}
    decoy_id = "12D3KooWDecoyBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"

    clean_argv = [
        "/bin/daemon-libp2p",
        "--listen",
        f"0.0.0.0:{DAEMON_PORT}",
        "--upstream",
        "http://127.0.0.1:9",
        "--libp2p-listen",
        f"/ip4/127.0.0.1/tcp/{LIBP2P_BASE_PORT}",
        "--libp2p-bootstrap",
        boot,
        "--libp2p-scope",
        LIBP2P_SCOPE,
    ]

    # BEFORE (clean): the oracle must NOT bite the legitimate consumer argv.
    clean_problems = check_libp2p_no_injection(clean_argv, boot, prov_id, prov_addrs)
    if clean_problems:
        print(
            f"no-injection self-test FAILED: clean consumer argv wrongly flagged: "
            f"{clean_problems}",
            file=sys.stderr,
        )
        return 2

    # AFTER (the bypass): inject P's LISTEN ADDRESS as a 2nd bootstrap entry under a
    # decoy PeerId. The old oracle (PeerId-absent + no --libp2p-provider-addr) would NOT
    # bite this; the strengthened one MUST - specifically on the provider listen addr.
    injected_addr_argv = clean_argv + [
        "--libp2p-bootstrap",
        f"{decoy_id}@{prov_listen}",
    ]
    addr_problems = check_libp2p_no_injection(
        injected_addr_argv, boot, prov_id, prov_addrs
    )
    if not any(prov_listen in p for p in addr_problems):
        print(
            "no-injection self-test FAILED: injecting P's listen address as a decoy-id "
            f"bootstrap entry did NOT bite the oracle (problems={addr_problems}) - the "
            "bypass is still open",
            file=sys.stderr,
        )
        return 2

    # AFTER (direct id): inject P's REAL PeerId as a bootstrap entry - must also bite.
    injected_id_argv = clean_argv + [
        "--libp2p-bootstrap",
        f"{prov_id}@/ip4/127.0.0.1/tcp/1",
    ]
    id_problems = check_libp2p_no_injection(injected_id_argv, boot, prov_id, prov_addrs)
    if not any(prov_id in p for p in id_problems):
        print(
            "no-injection self-test FAILED: injecting P's PeerId as a bootstrap entry "
            f"did NOT bite the oracle (problems={id_problems})",
            file=sys.stderr,
        )
        return 2

    # AFTER (--libp2p-provider-addr): the legacy hand-fed dial flag must still bite.
    flag_argv = clean_argv + ["--libp2p-provider-addr", f"{prov_id}@{prov_listen}"]
    flag_problems = check_libp2p_no_injection(flag_argv, boot, prov_id, prov_addrs)
    if not flag_problems:
        print(
            "no-injection self-test FAILED: --libp2p-provider-addr injection not caught",
            file=sys.stderr,
        )
        return 2

    print(
        "e2e: no-injection oracle self-test passed - clean consumer argv is clean; "
        "injecting P's listen address under a decoy PeerId BITES; P's PeerId BITES; "
        "--libp2p-provider-addr BITES (AC#9 bypass closed)"
    )
    return 0


def explicit_barrier_self_test() -> int:
    """Container-free self-test of the explicit ready/go barrier: staggered worker
    startups must release together and overlap fully, and an early-exiting worker
    must not deadlock the surviving workers."""
    barrier_cmd = _client_barrier_cmd(explicit_barrier=True)
    # 4 workers with startup stagger (0..0.45s) exceeding the 0.25s work window:
    # without the barrier worker 0 finishes before worker 3 starts; with it all 4 overlap.
    stagger_s = [0.0, 0.15, 0.30, 0.45]
    clients: list[BackgroundClient] = []
    for delay in stagger_s:
        script = (
            f"sleep {delay}\n"
            f"{barrier_cmd}\n"
            "T0=$(date +%s%N)\n"
            "sleep 0.25\n"
            "T1=$(date +%s%N)\n"
            'echo "REALISE_RC=0"\n'
            'echo "REALISE_T0_NS=$T0"\n'
            'echo "REALISE_T1_NS=$T1"\n'
        )
        popen = subprocess.Popen(
            ["bash", "-c", script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        clients.append(BackgroundClient(popen))

    ready = release_explicit_barrier(clients, timeout=10.0)
    results = [c.wait_result(timeout=10.0) for c in clients]
    epochs = [_realise_epoch(r.stdout) for r in results]
    if ready != len(stagger_s) or not all(r.exit_code == 0 for r in results):
        print(
            f"explicit-barrier self-test FAILED: ready={ready}/{len(stagger_s)} "
            f"rcs={[r.exit_code for r in results]}",
            file=sys.stderr,
        )
        return 2
    if any(e is None for e in epochs):
        print(
            f"explicit-barrier self-test FAILED: missing epoch(s): {epochs}",
            file=sys.stderr,
        )
        return 2
    overlap = _max_overlap([e for e in epochs if e is not None])
    if overlap != len(stagger_s):
        print(
            f"explicit-barrier self-test FAILED: expected full {len(stagger_s)}-way "
            f"overlap across staggered starts, got {overlap} (epochs={epochs})",
            file=sys.stderr,
        )
        return 2

    # Early-exiting worker before BARRIER_READY must not deadlock the surviving worker.
    crasher = BackgroundClient(
        subprocess.Popen(
            ["bash", "-c", "exit 7"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    )
    survivor = BackgroundClient(
        subprocess.Popen(
            ["bash", "-c", f'{barrier_cmd}\necho "REALISE_RC=0"\n'],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
    )
    ready2 = release_explicit_barrier([crasher, survivor], timeout=5.0)
    res_crash = crasher.wait_result(timeout=5.0)
    res_ok = survivor.wait_result(timeout=5.0)
    if ready2 != 1 or res_crash.exit_code != 7 or res_ok.exit_code != 0:
        print(
            f"explicit-barrier early-exit self-test FAILED: ready={ready2} "
            f"crash_rc={res_crash.exit_code} ok_rc={res_ok.exit_code}",
            file=sys.stderr,
        )
        return 2

    print(
        "e2e: explicit-barrier self-test passed - staggered starts overlapped "
        f"{overlap}/{len(stagger_s)} and early-exit did not deadlock"
    )
    return 0


def peer_kill_trigger_self_test() -> int:
    """Container-free self-test of `_kill_provider_after_engage`: the kill must
    trigger on an observed in-flight provider dump process (not a blind sleep),
    ignore baseline dump pids, and refrain from killing when no dump starts."""

    class _FakeClient:
        def __init__(self, alive: bool = True) -> None:
            self._alive = alive

        def running(self) -> bool:
            return self._alive

    class _FakePod:
        def __init__(self, log_sequence: list[str]) -> None:
            self._logs = log_sequence
            self._idx = 0
            self.killed: list[str] = []

        def logs(self, role: str) -> str:
            assert role == "lp-consumer"
            out = self._logs[min(self._idx, len(self._logs) - 1)]
            self._idx += 1
            return out

        def kill(self, role: str) -> None:
            self.killed.append(role)

    # Case 1: discovery happened, but only a stale baseline dump pid exists -> must NOT kill.
    pod1 = _FakePod([f"{_CONSUMER_DISCOVERY_MARKER} h1\n"])
    fired1 = _kill_provider_after_engage(
        pod1,  # type: ignore[arg-type]
        0,
        baseline_discoveries=0,
        baseline_dump_pids={42},
        client=_FakeClient(True),  # type: ignore[arg-type]
        deadline_s=0.15,
        observe_dump_pids=lambda _pod, _role="lp-provider": {42},
    )
    if fired1 or pod1.killed:
        print(
            f"peer-kill trigger self-test FAILED (no-dump control): "
            f"fired={fired1} killed={pod1.killed}",
            file=sys.stderr,
        )
        return 2

    # Case 2: discovery advances, then a new dump pid appears -> kills immediately on observation.
    pod2 = _FakePod(["", f"{_CONSUMER_DISCOVERY_MARKER} h1\n"])
    polls = 0

    def _observe(_pod, _role: str = "lp-provider") -> set[int]:
        nonlocal polls
        polls += 1
        return {42} if polls < 3 else {42, 99}

    t0 = time.monotonic()
    fired2 = _kill_provider_after_engage(
        pod2,  # type: ignore[arg-type]
        0,
        baseline_discoveries=0,
        baseline_dump_pids={42},
        client=_FakeClient(True),  # type: ignore[arg-type]
        deadline_s=5.0,
        observe_dump_pids=_observe,
    )
    elapsed = time.monotonic() - t0
    if not fired2 or pod2.killed != ["lp-provider"] or polls != 3 or elapsed > 0.5:
        print(
            f"peer-kill trigger self-test FAILED (observed dump): "
            f"fired={fired2} killed={pod2.killed} polls={polls} elapsed={elapsed:.3f}s",
            file=sys.stderr,
        )
        return 2

    # Case 3: client exits before provider dump spawns -> exits promptly without killing.
    pod3 = _FakePod([f"{_CONSUMER_DISCOVERY_MARKER} h1\n"])
    fired3 = _kill_provider_after_engage(
        pod3,  # type: ignore[arg-type]
        0,
        baseline_discoveries=0,
        baseline_dump_pids=set(),
        client=_FakeClient(False),  # type: ignore[arg-type]
        deadline_s=5.0,
        observe_dump_pids=lambda _pod, _role="lp-provider": set(),
    )
    if fired3 or pod3.killed:
        print(
            f"peer-kill trigger self-test FAILED (early client exit): "
            f"fired={fired3} killed={pod3.killed}",
            file=sys.stderr,
        )
        return 2

    print(
        "e2e: peer-kill trigger self-test passed - kills only on observed new "
        f"provider dump pid (elapsed={elapsed:.3f}s)"
    )
    return 0


def narinfo_hold_kill_self_test() -> int:
    """Container-free self-test of `_kill_daemon_at_held_narinfo`: kills only
    once the proxy reports a held narinfo path, and refrains from killing when
    nothing is held or the client exits early."""

    class _FakeClient:
        def __init__(self, alive: bool = True) -> None:
            self._alive = alive

        def running(self) -> bool:
            return self._alive

    class _FakePod:
        def __init__(self, sequence: list[str | None]) -> None:
            self._seq = sequence
            self._idx = 0
            self.killed: list[str] = []

        def proxy_held_narinfo(self) -> str | None:
            out = self._seq[min(self._idx, len(self._seq) - 1)]
            self._idx += 1
            return out

        def kill(self, role: str) -> None:
            self.killed.append(role)

    # Case 1: nothing held before client exits -> returns None, never kills.
    pod1 = _FakePod([None])
    got1 = _kill_daemon_at_held_narinfo(
        pod1,  # type: ignore[arg-type]
        _FakeClient(False),  # type: ignore[arg-type]
        deadline_s=5.0,
    )
    if got1 is not None or pod1.killed:
        print(
            f"narinfo-hold self-test FAILED (no-hold): got={got1!r} killed={pod1.killed}",
            file=sys.stderr,
        )
        return 2

    # Case 2: proxy holds a narinfo after two polls -> kills daemon immediately and returns path.
    pod2 = _FakePod([None, None, "/abc123.narinfo"])
    got2 = _kill_daemon_at_held_narinfo(
        pod2,  # type: ignore[arg-type]
        _FakeClient(True),  # type: ignore[arg-type]
        deadline_s=5.0,
    )
    if got2 != "/abc123.narinfo" or pod2.killed != ["daemon"]:
        print(
            f"narinfo-hold self-test FAILED (held): got={got2!r} killed={pod2.killed}",
            file=sys.stderr,
        )
        return 2

    print("e2e: narinfo-hold kill self-test passed - kills only on held narinfo")
    return 0


def substituter_errors_config_self_test() -> int:
    """Container-free self-test of `e2e_substituter_errors`: verifies the
    client script parses cleanly, does not hardcode a load-sensitive 1 s
    connect-timeout, and passes a generous per-arm connect-timeout."""
    import ast
    import e2e_substituter_errors

    ast.parse(e2e_substituter_errors.CLIENT)
    if e2e_substituter_errors.GENEROUS_CONNECT_TIMEOUT_S < 10:
        print(
            "substituter-errors self-test FAILED: generous connect-timeout too low: "
            f"{e2e_substituter_errors.GENEROUS_CONNECT_TIMEOUT_S}",
            file=sys.stderr,
        )
        return 2
    if "connect-timeout = 1" in e2e_substituter_errors.CLIENT:
        print(
            "substituter-errors self-test FAILED: CLIENT still hardcodes "
            "connect-timeout = 1",
            file=sys.stderr,
        )
        return 2
    if (
        "connect_timeout_s" not in e2e_substituter_errors.CLIENT
        or "'connect-timeout'" not in e2e_substituter_errors.CLIENT
    ):
        print(
            "substituter-errors self-test FAILED: CLIENT does not parameterize "
            "and report connect-timeout",
            file=sys.stderr,
        )
        return 2
    print(
        "e2e: substituter-errors config self-test passed - per-arm connect-timeout "
        f"(generous={e2e_substituter_errors.GENEROUS_CONNECT_TIMEOUT_S}s)"
    )
    return 0


def _copy_seed_narinfos(fixtures: Fixtures, seed_dir: Path, seeds) -> None:
    """Copy each seed's SIGNED narinfo (fixture cache key) beside the raw NAR, under
    `<seed_dir>/narinfos/<store_hash>.narinfo`, so the PROVIDER container can PROVE each
    seeded NAR public through the trusted-key signature gate (TASK-103) before it announces
    over the bootstrapped DHT. The operator naming a seed does NOT make it public - only this
    trusted narinfo signature does, so the provider is handed the exact narinfo, not a
    blanket 'trust my paths' flag."""
    narinfos = seed_dir / "narinfos"
    narinfos.mkdir(parents=True, exist_ok=True)
    for s in seeds:
        store_hash = libp2p_store_hash(s.store_path)
        src = fixtures.cache / fx.narinfo_name(s.store_path)
        if not src.is_file():
            die(
                f"_copy_seed_narinfos: no signed narinfo at {src} for seed {s.store_path}"
            )
        shutil.copy2(src, narinfos / f"{store_hash}.narinfo")


def _s7_seeds(ctx: Ctx, tag: str, attr: str):
    """Materialise `attr`'s raw NAR into a fresh seed dir; return
    (seed_dir, (that_seed,), target_store_path). The provider is given exactly this
    seed. The dedicated BOOT node holds NO content in either arm, so a peer-served
    target can only have come from a DHT-resolved dial to the provider."""
    seed_dir, seeds = build_p2p_seed_dir(
        ctx.fixtures, ctx.scratch / f"s7-{tag}-seed", [attr]
    )
    # TASK-103: also stage the seed's SIGNED narinfo so the provider can prove it public.
    _copy_seed_narinfos(ctx.fixtures, seed_dir, seeds)
    return seed_dir, (seeds[0],), ctx.fixtures.store_path(S7_TARGET)


def scenario_s7_libp2p(ctx: Ctx, expect) -> None:
    """S7 core: a real nix build served from a peer over libp2p, discovered via kad
    (NOT injected), byte-identical, with 0 upstream NAR egress; PLUS the F1
    load-bearing control (kill the provider -> the DHT-mediated peer path is the only
    route to the target -> the build falls back to upstream).

    Topology (3 real daemon containers): BOOT (a pure kad router holding NO content),
    PROVIDER P (seeds the target), CONSUMER C (bootstraps to BOOT ALONE). C is NEVER
    told P's dial address; it discovers P via kad get_providers and resolves P's
    address via kad peer-routing (inside the fabric).
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "core", S7_TARGET)
    target_size = prov_seeds[0].nar_size

    with Pod(
        ctx,
        "s7",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
    ) as pod:
        # -- no-injection oracle: C's argv proves it was never handed P's address --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        expect(
            bool(prov_id) and prov_id not in joined,
            "S7 no-injection: consumer argv does NOT contain the provider's PeerId",
            f"prov_id={prov_id!r} argv={joined!r}",
        )
        expect(
            "--libp2p-provider-addr" not in argv,
            "S7 no-injection: consumer has NO --libp2p-provider-addr (dial resolved via kad)",
            f"argv={joined!r}",
        )
        # STRENGTHENED oracle (closes the decoy-PeerId bootstrap-injection bypass): the
        # consumer's --libp2p-bootstrap set must be EXACTLY the real BOOT node, and no
        # entry may resolve to P's listen address or PeerId. Without this, a consumer
        # given `--libp2p-bootstrap <decoy>@<P's listen>` would dial P directly and the
        # leg would LOOK kad-discovered. Proven to BITE by `e2e_harness.py --self-test`.
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "S7 no-injection: consumer --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider listen-addr or PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} "
            f"prov_addrs={sorted(prov_addrs)!r} argv={joined!r}",
        )

        # -- ARM A (positive): C discovers+resolves+fetches the target from P --
        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle (see LIBP2P_CONVERGE_S)
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S7: real nix build completes with the NAR served by P over libp2p",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            f"S7 S1 byte-identity: {S7_TARGET} NarHash matches the signed upstream",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        stats = pod.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        ninfo_up = stats["upstream"].get("narinfo", 0)
        # THE oracle: 0 upstream NAR egress. Attribution to the peer is by construction
        # here - BOOT (C's only direct peer) holds NO content, so target bytes could
        # only have come from a DHT-discovered+resolved dial to P. (There is no libp2p
        # provider-side served-bytes counter yet - the LIBP2P-SERVED-TOTAL analogue of
        # IROH-SERVED-TOTAL is a follow-up; the proxy egress ledger is the ground truth.)
        expect(
            nar_up == 0,
            "S7 oracle: 0 upstream NAR egress (the target was peer-served, not fetched "
            "from the cache) - want target_size>0",
            f"upstream.nar={nar_up} target_size={target_size}",
        )
        expect(
            ninfo_up > 0,
            "S7 context: narinfo egress is NONZERO (wave-2a serves narinfo upstream)",
            f"upstream.narinfo={ninfo_up}",
        )

        # -- ARM B (F1 load-bearing control): kill P; the target is now unreachable via
        # any peer (BOOT holds no content), so C must fall back to upstream. This
        # proves the DHT-mediated peer path (discover P -> resolve P's address -> dial P)
        # is LOAD-BEARING: remove P and the same build's NAR comes from the cache. --
        pod.kill("lp-provider")
        pod.proxy_reset()
        res2 = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res2.exit_code == 0,
            "S7 load-bearing control: build still succeeds via upstream when P is dead",
            res2.stderr[-800:],
        )
        got2 = res2.narhash(target_sp)
        expect(
            got2 == fixtures.nar_hash(S7_TARGET),
            "S7 load-bearing control: still byte-identical (served by upstream fallback)",
            f"got={got2}",
        )
        nar_up2 = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up2 >= 1,
            "S7 load-bearing control: upstream served the FULL NAR once P is dead "
            "(falsifies the 0-egress - the peer path to P was load-bearing, not a "
            "pre-open/local shortcut)",
            f"upstream.nar={nar_up2}",
        )


def scenario_libp2p_bootstrap_outage(ctx: Ctx, expect) -> None:
    """TASK-242 item 3: the dependency-outage DRILL promoted from the in-process observability seam
    (TASK-240 drill 2) to a REAL container/network fault.

    A 3-daemon libp2p topology (BOOT + provider P + consumer C), with C running the PRIMARY
    /bin/daemon-libp2p binary — the one carrying the operator surface — on a loopback
    `--status-listen`. The drill:

      1. converged + healthy: the LIVE `--status` (read via the SHIPPED admin client from inside C's
         container) reports `bootstrap_healthy=1/1`, `fallback_reason=none`, and `peer_path=direct`
         (C dials its sole bootstrap BOOT directly — this exercises the TASK-242 live direct/relay
         detection end to end in a container, not just the unit bite);
      2. INJECT the outage at the CONTAINER level: `podman kill` the BOOT process;
      3. the live status flips to `bootstrap_healthy=0/1` + `fallback_reason=bootstrap-outage`, read
         from the ACTUAL swarm `is_connected` state (not a mocked snapshot);
      4. the S2 ADDITIVE INVARIANT holds THROUGH the outage: a real `nix build` still succeeds via
         the daemon's HTTP-upstream fallback — the store is never blocked.

    MUTATION: a surface not reading live `is_connected` keeps `1/1` after the kill (reddens step 3);
    a `peer_path` hardcoded to none/unknown reddens the step-1 `direct` assertion; a broken fallback
    reddens step 4.

    HONEST SCOPE: the other three TASK-240 drills stay IN-PROCESS. Restart-identity and
    exhausted-budget inject at seams with no natural container/network analogue (a durable-seed
    restart; an in-memory announce ledger), and kill-switch is a static profile assertion the
    `libp2p-leech` scenario already proves peer-side; this drill containerizes the one whose fault IS
    a network/process event (a bootstrap dying).
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "outage", S7_TARGET)
    with Pod(
        ctx,
        "lp-outage",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_consumer_status_port=LIBP2P_STATUS_PORT,
    ) as pod:
        time.sleep(LIBP2P_CONVERGE_S)

        # 1. Converged + healthy: the sole bootstrap is connected, over a DIRECT path.
        healthy = pod.libp2p_consumer_status()
        expect(
            "bootstrap_healthy=1/1" in healthy,
            "TASK-242 drill: converged consumer reports its sole bootstrap healthy (live is_connected)",
            f"status={healthy!r}",
        )
        expect(
            "peer_path=direct" in healthy,
            "TASK-242 drill: live peer_path is DIRECT (C dials BOOT directly) - direct/relay "
            "detection wired end to end, not a hardcoded placeholder",
            f"status={healthy!r}",
        )
        expect(
            "fallback_reason=none" in healthy,
            "TASK-242 drill: no fallback reason while the bootstrap is healthy",
            f"status={healthy!r}",
        )

        # 2. INJECT the outage at the container level: kill BOOT.
        pod.kill("lp-boot")

        # 3. Poll the LIVE surface until bootstrap health degrades. Bounded (~60s) so a genuinely
        #    stuck flip FAILS rather than hangs; the flip is the swarm's real ConnectionClosed once
        #    BOOT's container (and its TCP endpoint) is gone.
        outaged = ""
        for _ in range(120):
            outaged = pod.libp2p_consumer_status()
            if "bootstrap_healthy=0/1" in outaged:
                break
            time.sleep(0.5)
        expect(
            "bootstrap_healthy=0/1" in outaged,
            "TASK-242 drill: killing BOOT flips the LIVE status to 0/1 healthy (real is_connected, "
            "not a mocked snapshot)",
            f"status={outaged!r}",
        )
        expect(
            "fallback_reason=bootstrap-outage" in outaged,
            "TASK-242 drill: the surface ATTRIBUTES the fallback to the bootstrap outage",
            f"status={outaged!r}",
        )

        # 4. S2 additive invariant: a real nix build STILL succeeds via the HTTP upstream fallback.
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "TASK-242 drill S2 additive invariant: a nix build still succeeds with BOOT dead "
            "(the fetch folds to the HTTP upstream; the store is never blocked)",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "TASK-242 drill S2: the fallback-served NAR is byte-identical to the signed upstream",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )


def scenario_s7_libp2p_miss(ctx: Ctx, expect) -> None:
    """S7 MISS arm: a NAR that NO peer announces -> a clean libp2p kad miss -> upstream
    fallback, build still succeeds. The provider seeds only the DECOY (`app`); the
    consumer builds the target (`lib`), which no provider holds, so `find_providers`
    misses and the daemon serves it from the cache."""
    fixtures = ctx.fixtures
    # The provider seeds the DECOY only; neither it nor BOOT announces the target.
    seed_dir, decoy_seeds, target_sp = _s7_seeds(ctx, "miss", S7_DECOY)
    with Pod(
        ctx,
        "s7-miss",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=decoy_seeds,
        libp2p_trusted_key=fixtures.public_key,
    ) as pod:
        time.sleep(LIBP2P_CONVERGE_S)
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S7 miss: build succeeds via upstream when no peer announces the target",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "S7 miss: byte-identical (served by upstream after the kad miss)",
            f"got={got}",
        )
        nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up >= 1,
            "S7 miss: upstream actually served the NAR (kad miss -> fallback engaged, "
            "not a silent local hit)",
            f"upstream.nar={nar_up}",
        )


def scenario_s7_libp2p_netns(ctx: Ctx, expect) -> None:
    """S7 on a SEPARATE-NETNS routed topology - fully discharge the F1 caveat that
    the shared-pod S7 (scenario_s7_libp2p) could not: that address-RESOLUTION (kad
    peer-routing) is load-bearing INDEPENDENTLY of a shared-loopback shortcut / a
    kad-query pre-open.

    Each daemon is its OWN `--network` container (own netns, own 127.0.0.1); C sits
    on net-c, P/BOOT/proxy/origin on net-p, joined by podman host routing. Two arms,
    a MINIMAL PAIR whose ONLY difference is P's `--libp2p-listen`:

      * POSITIVE: P announces its ROUTABLE net-p IP. C - told ONLY BOOT - discovers P
        via kad get_providers and RESOLVES P's dial address via kad peer-routing, then
        fetches the NAR byte-identical with 0 upstream NAR egress.
      * RESOLUTION-ONLY-BROKEN CONTROL: P announces ONLY `/ip4/127.0.0.1`. P is alive,
        announces the SAME content, and is reachable at its routable net-p IP (PROVEN
        by an HTTP probe from inside C's netns). But the address C resolves for P is
        `127.0.0.1`, which in C's own separate netns is C's empty loopback -> the dial
        fails -> upstream fallback (`upstream.nar>=1`). RESOLUTION was load-bearing:
        break only it, with P up and the path present, and the peer-serve vanishes.

    The oracle BITES: positive 0-egress vs control >=1 egress, the sole delta being
    which address P published for C to resolve.
    """
    fixtures = ctx.fixtures

    # -- ARM A (positive): resolution succeeds, peer serves, 0 upstream NAR egress --
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "netns", S7_TARGET)
    with Libp2pNetnsTopology(
        ctx,
        "s7netns",
        fixtures.cache,
        seed_dir,
        prov_seeds,
        expect,
        provider_loopback_only=False,
        libp2p_trusted_key=fixtures.public_key,
    ) as topo:
        prov_id = topo.provider_identity[0] if topo.provider_identity else ""
        prov_listen = topo.provider_identity[1] if topo.provider_identity else ""
        argv = topo.consumer_argv()
        joined = " ".join(argv)
        expect(
            bool(prov_id) and prov_id not in joined,
            "S7-netns no-injection: consumer argv omits the provider's PeerId",
            f"prov_id={prov_id!r} argv={joined!r}",
        )
        expect(
            "--libp2p-provider-addr" not in argv,
            "S7-netns no-injection: consumer has NO --libp2p-provider-addr",
            f"argv={joined!r}",
        )
        # The positive arm's provider announced a ROUTABLE (non-loopback) address -
        # the very thing the control withholds. Pin it so the minimal pair is honest.
        expect(
            "/ip4/127.0.0.1/" not in prov_listen
            and Libp2pNetnsTopology.IP_PROVIDER in prov_listen,
            "S7-netns positive: provider announced its ROUTABLE net-p address",
            f"listen={prov_listen!r}",
        )

        time.sleep(LIBP2P_NETNS_CONVERGE_S)
        topo.proxy_reset()
        res = topo.client_run([target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "S7-netns positive: nix build completes with the NAR served by P over libp2p",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "S7-netns positive byte-identity: NarHash matches the signed upstream",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        stats = topo.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        ninfo_up = stats["upstream"].get("narinfo", 0)
        expect(
            nar_up == 0,
            "S7-netns positive oracle: 0 upstream NAR egress (peer-served across the "
            "routed netns via a kad-RESOLVED routable address)",
            f"upstream.nar={nar_up}",
        )
        expect(
            ninfo_up > 0,
            "S7-netns positive context: narinfo egress is NONZERO (served upstream)",
            f"upstream.narinfo={ninfo_up}",
        )

    # -- ARM B (resolution-only-broken control): P alive + reachable, but publishes a
    # non-routable loopback address -> C cannot resolve a dialable address -> fallback.
    seed_dir2, prov_seeds2, target_sp2 = _s7_seeds(ctx, "netns-ctl", S7_TARGET)
    with Libp2pNetnsTopology(
        ctx,
        "s7netnsctl",
        fixtures.cache,
        seed_dir2,
        prov_seeds2,
        expect,
        provider_loopback_only=True,
        libp2p_trusted_key=fixtures.public_key,
    ) as topo:
        prov_listen = topo.provider_identity[1] if topo.provider_identity else ""
        # The control's SINGLE knob: P published ONLY a loopback address.
        expect(
            "/ip4/127.0.0.1/" in prov_listen
            and Libp2pNetnsTopology.IP_PROVIDER not in prov_listen,
            "S7-netns control: provider announced ONLY a non-routable loopback address "
            "(the resolution leg's input is now unusable from C's separate netns)",
            f"listen={prov_listen!r}",
        )
        # LOAD-BEARING EVIDENCE: from INSIDE C's netns, P's ROUTABLE net-p IP answers
        # HTTP. So P is UP and the net-c -> net-p path EXISTS; only the RESOLVED libp2p
        # address is broken. Without this, a fallback could be blamed on P being down.
        status, body = topo.provider_reachable_from_consumer()
        expect(
            status == 200,
            "S7-netns control: P is ALIVE + REACHABLE from C's netns at its routable "
            "net-p IP (so the fallback below isolates RESOLUTION, not liveness/path)",
            f"status={status} body={body[:200]!r}",
        )

        time.sleep(LIBP2P_NETNS_CONVERGE_S)
        topo.proxy_reset()
        res = topo.client_run([target_sp2], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "S7-netns control: build still succeeds via upstream fallback",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp2)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "S7-netns control: still byte-identical (served by upstream fallback)",
            f"got={got}",
        )
        nar_up = topo.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up >= 1,
            "S7-netns control ORACLE BITE: upstream served the FULL NAR because C could "
            "not RESOLVE a dialable address for P (P alive + reachable) - resolution is "
            "load-bearing, discharging the F1 caveat that the shared-pod S7 could not",
            f"upstream.nar={nar_up}",
        )
        # Corroboration that the fallback isolates RESOLUTION, not DISCOVERY: C's daemon
        # log shows it DISCOVERED provider record(s) via kad but none yielded bytes
        # (the dial to the loopback-resolved address failed) - NOT the "libp2p-kad miss"
        # that a discovery failure would log. So get_providers (discovery) succeeded and
        # only the address-resolution/dial leg broke. (Distinct code paths in
        # daemon-core/src/peer_source.rs: Lookup::Miss vs the "discovered ... but none
        # yielded verified bytes" per-offer-failure return.)
        clog = topo.logs("lp-consumer")
        expect(
            "provider record(s) for" in clog
            and "none yielded verified bytes" in clog
            and "libp2p-kad miss" not in clog,
            "S7-netns control: consumer DISCOVERED P via kad (found provider record(s)) "
            "but could not resolve a dialable address - the fallback is a RESOLUTION "
            "failure, NOT a discovery miss",
            f"consumer log tail: {clog[-700:]!r}",
        )


def _s8_store_seeds(ctx: Ctx):
    """STORE-supply provider inputs (TASK-194): stage NO .nar. Return
    (narinfo_dir, (that_seed,), target_store_path). `narinfo_dir` carries ONLY the seed's
    SIGNED narinfo under narinfos/<store_hash>.narinfo, so the provider can prove the path
    PUBLIC before announcing it; the provider realises the REAL /nix/store path itself and
    serves it via `nix-store --dump`. The provider container thus holds no .nar file at all,
    which is the property under test."""
    fixtures = ctx.fixtures
    entry = fixtures.entry(S7_TARGET)
    seed = P2pSeed(
        # `filename` is NEVER materialised in store mode (no .nar is mounted); it exists only
        # to satisfy the P2pSeed shape the identity-await + announce line read.
        filename=f"{entry['nar_hash'].split(':', 1)[1]}.nar",
        nar_hash=entry["nar_hash"],
        nar_size=entry["nar_size"],
        store_path=entry["store_path"],
    )
    narinfo_dir = ctx.scratch / "s8-store-narinfos"
    narinfo_dir.mkdir(parents=True)
    _copy_seed_narinfos(fixtures, narinfo_dir, [seed])
    return narinfo_dir, (seed,), fixtures.store_path(S7_TARGET)


def _store_supply_seeds(ctx: Ctx, attr: str, tag: str):
    """STORE-supply provider inputs for an ARBITRARY fixture `attr` - the generalisation
    of `_s8_store_seeds` (which is pinned to S7_TARGET) so the peer-kill-mid-nar scenario
    can drive the 110 MiB `big` payload through the SAME store-dump serve path.

    Stages ONLY the seed's SIGNED narinfo under a fresh `<tag>-store-narinfos/` dir (never
    a .nar); the provider realises the real /nix/store path itself at boot and regenerates
    the NAR on demand via `nix-store --dump`. Returns (narinfo_dir, (seed,), store_path).
    """
    fixtures = ctx.fixtures
    entry = fixtures.entry(attr)
    seed = P2pSeed(
        # `filename` is NEVER materialised in store mode (no .nar is mounted); it exists
        # only to satisfy the P2pSeed shape the identity-await + announce line read.
        filename=f"{entry['nar_hash'].split(':', 1)[1]}.nar",
        nar_hash=entry["nar_hash"],
        nar_size=entry["nar_size"],
        store_path=entry["store_path"],
    )
    narinfo_dir = ctx.scratch / f"{tag}-store-narinfos"
    narinfo_dir.mkdir(parents=True)
    _copy_seed_narinfos(fixtures, narinfo_dir, [seed])
    return narinfo_dir, (seed,), fixtures.store_path(attr)


def scenario_s8_libp2p_store(ctx: Ctx, expect) -> None:
    """S8 (TASK-194 / TASK-191 AC#3): a libp2p provider serves a REAL /nix/store path it
    realised but NEVER held as a .nar file. It regenerates the NAR on demand via
    `nix-store --dump` (store-supply mode, `--libp2p-provide-store`), announces it through
    the SAME verification-gated public door as S7, and a consumer - told ONLY BOOT -
    discovers it via kad and fetches it BYTE-IDENTICAL with 0 upstream NAR egress. The
    kill-P control (upstream fallback serves the full NAR) keeps the peer path load-bearing.

    STORE-supply DELTA from S7: the provider mounts NO .nar (only the signed narinfo, to
    prove the path public); it realises the store path from the origin at boot and holds it
    as unpacked files nix manages. Proven at the boundary by the provider's OWN log - it
    announces via LIBP2P-PROVIDE-STORE (the store-dump path) and NEVER via LIBP2P-SEED.
    """
    fixtures = ctx.fixtures
    narinfo_dir, prov_seeds, target_sp = _s8_store_seeds(ctx)
    target_size = prov_seeds[0].nar_size

    # HOST-side no-.nar oracle: the ONLY thing the provider mounts is signed narinfo(s) -
    # not a single .nar file. (Its /nix/store copy of the path is realised in-container.)
    staged = sorted(p.name for p in narinfo_dir.rglob("*") if p.is_file())
    expect(
        bool(staged) and not any(n.endswith(".nar") for n in staged),
        "S8 no-.nar: the provider's mount stages ONLY signed narinfo(s), never a .nar",
        f"staged={staged!r}",
    )

    with Pod(
        ctx,
        "s8",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=narinfo_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_store_supply=True,
    ) as pod:
        # -- store-supply path exercised: provider realised the path + announced via
        # nix-store --dump (LIBP2P-PROVIDE-STORE), NOT the seed-nar path (LIBP2P-SEED) --
        plog = pod.logs("lp-provider")
        expect(
            "STORE-SUPPLY: realised + dumpable" in plog,
            "S8 store-supply: provider REALISED the store path and proved it dumpable at boot",
            f"provider log tail: {plog[-700:]!r}",
        )
        expect(
            "LIBP2P-PROVIDE-STORE narhash=" in plog
            and "LIBP2P-SEED narhash=" not in plog,
            "S8 store-supply: provider announced via the STORE-DUMP path "
            "(LIBP2P-PROVIDE-STORE), never the seed-nar path (LIBP2P-SEED) - no .nar at rest",
            f"provider log tail: {plog[-700:]!r}",
        )

        # -- no-injection oracle (the hardened AC#9 guard, identical to S7): C's argv proves
        # it was NEVER handed P's address; discovery is genuinely via kad from BOOT alone. --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "S8 no-injection: consumer --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider addr/PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} "
            f"prov_addrs={sorted(prov_addrs)!r} argv={joined!r}",
        )

        # -- ARM A (positive): C discovers+resolves+fetches the store-dumped NAR from P --
        time.sleep(LIBP2P_CONVERGE_S)
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S8: nix build completes with the NAR store-dumped + served by P over libp2p",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            f"S8 byte-identity: {S7_TARGET} NarHash matches the signed upstream (the "
            "nix-store --dump bytes BLAKE3-match the announced content)",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        stats = pod.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        ninfo_up = stats["upstream"].get("narinfo", 0)
        expect(
            nar_up == 0,
            "S8 oracle: 0 upstream NAR egress (the target was store-dumped + peer-served, "
            "not fetched from the cache) - want target_size>0",
            f"upstream.nar={nar_up} target_size={target_size}",
        )
        expect(
            ninfo_up > 0,
            "S8 context: narinfo egress is NONZERO (served upstream)",
            f"upstream.narinfo={ninfo_up}",
        )

        # -- ARM B (kill-P control): remove P -> the DHT-mediated peer path is the only route
        # to the target (BOOT holds no content), so C must fall back to upstream, which serves
        # the FULL NAR. Falsifies the 0-egress: the store-dumped peer serve was load-bearing. --
        pod.kill("lp-provider")
        pod.proxy_reset()
        res2 = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res2.exit_code == 0,
            "S8 kill-P control: build still succeeds via upstream when P is dead",
            res2.stderr[-800:],
        )
        got2 = res2.narhash(target_sp)
        expect(
            got2 == fixtures.nar_hash(S7_TARGET),
            "S8 kill-P control: still byte-identical (served by upstream fallback)",
            f"got={got2}",
        )
        nar_up2 = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up2 >= 1,
            "S8 kill-P control: upstream served the FULL NAR once P is dead (the store-dumped "
            "peer serve was load-bearing, not a pre-open/local shortcut)",
            f"upstream.nar={nar_up2}",
        )


def scenario_s9_libp2p_grow(ctx: Ctx, expect) -> None:
    """S9 (TASK-77 announce-after-fetch): the swarm GROWS. Node A holds NOTHING at boot; it
    FETCHES the target from UPSTREAM through its OWN daemon, becomes a discoverable HOLDER
    (announce-after-fetch: it registers the realised /nix/store path + announces it through the
    verification-gated public door), and a SECOND consumer B - told ONLY BOOT - then discovers A
    via kad and fetches the target FROM A with 0 upstream NAR egress.

    Topology (3 real daemon containers): BOOT (pure kad router, no content), A (a
    `--libp2p-announce-after-fetch` provider with an EMPTY initial supply set), B (a plain
    consumer). The growth is attributed by construction: A's first fetch came from UPSTREAM
    (proxy NAR egress > 0), and B's fetch came from A (proxy NAR egress == 0, and BOOT holds
    nothing, so A is the only possible source). The kill-A control proves A was load-bearing.

    This is the swarm-GROWTH delta from S7/S8, where the provider is PRE-SEEDED: here A acquires
    the content by fetching and then propagates it, so popular paths gain holders naturally.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "grow", S7_TARGET)
    target_nar_hash = fixtures.nar_hash(S7_TARGET)
    a_daemon = f"http://127.0.0.1:{DAEMON_PORT + 1}"

    with Pod(
        ctx,
        "s9",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_announce_after_fetch=True,
    ) as pod:
        # -- A boots holding NOTHING: announce-after-fetch enabled, no static supply announced --
        plog = pod.logs("lp-provider")
        expect(
            "LIBP2P-ANNOUNCE-AFTER-FETCH enabled budget=" in plog,
            "S9: A boots in announce-after-fetch mode",
            f"provider log tail: {plog[-700:]!r}",
        )
        expect(
            "LIBP2P-PROVIDE-STORE narhash=" not in plog
            and "LIBP2P-SEED narhash=" not in plog
            and "LIBP2P-ANNOUNCE-AFTER-FETCH narhash=" not in plog,
            "S9: A announces NOTHING at boot (it holds no content until it fetches)",
            f"provider log tail: {plog[-700:]!r}",
        )

        # -- no-injection oracle (identical to S7/S8): B was NEVER handed A's address --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "S9 no-injection: B's --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider addr/PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} argv={joined!r}",
        )

        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle

        # -- STEP 1: A FETCHES the target from UPSTREAM through its OWN daemon, materialising the
        # path into A's store and firing announce-after-fetch. --
        pod.proxy_reset()
        realise = pod.exec(
            "lp-provider",
            [
                "bash",
                "-lc",
                (
                    f"nix-store --realise {shlex.quote(target_sp)} "
                    f"--option substituters {shlex.quote(a_daemon)} "
                    f"--option trusted-public-keys {shlex.quote(fixtures.public_key)} "
                    f"--option require-sigs true --option substitute true"
                ),
            ],
            check=False,
        )
        expect(
            realise.returncode == 0,
            "S9 step1: A realises the target through its OWN daemon (fetch from upstream origin) - "
            "A held nothing, so this is the growth SOURCE",
            (realise.stdout + realise.stderr)[-800:],
        )
        stats1 = pod.proxy_stats()
        a_nar_up = stats1["upstream"].get("nar", 0)
        # A fetches DIRECTLY from the origin (its upstream bypasses the proxy), so the proxy NAR
        # cache stays COLD. This is what makes B's serve cleanly attributable to A below and the
        # kill-A control a TRUE origin miss (no warm-cache confound). 0 here PROVES A did not warm
        # the proxy - the mutation that pointed A's upstream at the proxy would redden this AND the
        # kill-A control.
        expect(
            a_nar_up == 0,
            "S9 step1: A's fetch did NOT touch the proxy (A fetches origin-direct, so the proxy "
            "NAR cache stays cold - the growth attribution below is un-confounded)",
            f"proxy upstream.nar={a_nar_up}",
        )

        # -- STEP 2: A becomes a HOLDER - it announces the fetched path (bounded wait for the
        # announce-after-fetch marker naming the target's NarHash). --
        announced = False
        deadline = time.time() + READY_TIMEOUT_S
        while time.time() < deadline:
            plog = pod.logs("lp-provider")
            if (
                f"LIBP2P-ANNOUNCE-AFTER-FETCH narhash={target_nar_hash} content="
                in plog
            ):
                announced = True
                break
            time.sleep(0.5)
        expect(
            announced,
            "S9 step2: A ANNOUNCED the fetched path (became a discoverable holder for the target "
            "NarHash) via the verification-gated announce-after-fetch door",
            f"want narhash={target_nar_hash}; provider log tail: {pod.logs('lp-provider')[-900:]!r}",
        )
        time.sleep(LIBP2P_CONVERGE_S)  # let A's record propagate on the DHT

        # -- STEP 3 (the growth payoff): B discovers A via kad and fetches the target FROM A, with
        # 0 upstream NAR egress. BOOT holds nothing, so A is the only possible source. --
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S9 step3: B's build completes, served by A over libp2p (A grew the swarm)",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == target_nar_hash,
            f"S9 S1 byte-identity: {S7_TARGET} NarHash from A matches the signed upstream",
            f"got={got} want={target_nar_hash}",
        )
        b_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            b_nar_up == 0,
            "S9 GROWTH oracle: 0 upstream NAR egress on B's build - the target was served by A "
            "(a node that had only just FETCHED it), not by the cache",
            f"upstream.nar={b_nar_up}",
        )

        # -- STEP 4 (load-bearing control): kill A -> the only holder is gone (BOOT holds nothing),
        # so B must fall back to UPSTREAM, which serves the full NAR. Falsifies the 0-egress: A's
        # grown holder-serve was load-bearing, not a pre-open/local shortcut. --
        pod.kill("lp-provider")
        pod.proxy_reset()
        res2 = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res2.exit_code == 0,
            "S9 kill-A control: B's build still succeeds via upstream when A is dead",
            res2.stderr[-800:],
        )
        got2 = res2.narhash(target_sp)
        expect(
            got2 == target_nar_hash,
            "S9 kill-A control: still byte-identical (served by upstream fallback)",
            f"got={got2}",
        )
        nar_up2 = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up2 >= 1,
            "S9 kill-A control: upstream served the FULL NAR once A is dead (A's grown holder "
            "serve was load-bearing)",
            f"upstream.nar={nar_up2}",
        )


def scenario_libp2p_seed_and_grow(ctx: Ctx, expect) -> None:
    """S10 (TASK-278 ADDITIVE supply): ONE provider A carries BOTH a static `--libp2p-seed-nar S`
    AND `--libp2p-announce-after-fetch` - the exact combination the pre-278 mode-select SILENTLY
    DROPPED (announce-after-fetch selected the store/grow mode and ignored the seed).

    This scenario proves both supply legs live in ONE fabric:

      * SEED leg: consumer B fetches the static seed S peer-served from A, 0 upstream NAR egress -
        the seed is NOT dropped.
      * GROWTH leg: A self-fetches a DISTINCT path P' from origin, announces it, and B fetches P'
        peer-served, 0 upstream NAR egress - the announce-after-fetch hook still grows the swarm.

    Topology (3 real daemon containers): BOOT (pure kad router, no content), A (an ADDITIVE provider
    with a static seed S AND announce-after-fetch), B (a plain consumer bootstrapped to BOOT alone).

    MUTATION (restore the mode-select in the provider install path - `install_provider` in
    daemon-libp2p: build the store leg XOR the seed leg on `announce_after_fetch`): A never SERVES S from the union, so B's S fetch finds no provider
    record and falls back to UPSTREAM (upstream.nar>=1), reddening the SEED SERVE oracle specifically
    (STEP 1 below: 0 upstream NAR egress on B's S build), while the announce-after-fetch GROWTH leg
    stays green - attributable to the seed leg exactly as finding #1.

    The LOAD-BEARING oracle is the SERVE (0 upstream on a real fetch of S), NOT the boot-time
    `LIBP2P-SEED` announce-PRESENCE log line: a served byte proves the union's seed leg actually
    delivers, where a log line alone would only prove the provider CLAIMED to announce. The
    announce-presence and report-line checks below are corroborating boot signals, not the bite.

    NOTE (self-fetch of the seed): a node cannot libp2p-fetch its OWN announced content (it is the
    provider, it never discovers itself), so "the seed proven SERVED from the union under real fetch"
    is discharged by the SECOND consumer B fetching S from A over libp2p with 0 upstream (STEP 1) -
    the genuine cross-node serve of the seed leg - not by A fetching S from itself.
    """
    fixtures = ctx.fixtures
    # A Kademlia-only consumer has no certified LAN holdings authorizing a
    # compressed-to-raw rewrite. Serve app uncompressed at the origin so B
    # can ask A for both app and its lib dependency. Keep the original Nix
    # signature, reference set, store path, NarHash and NarSize unchanged.
    seed_dir, prov_seeds, seed_sp = _s7_seeds(ctx, "seed-and-grow", S7_TARGET)
    seed_nar_hash = fixtures.nar_hash(S7_TARGET)
    grow_sp = fixtures.store_path(S7_DECOY)
    grow_nar_hash = fixtures.nar_hash(S7_DECOY)
    scratch = ctx.scratch / "s10-origin"
    cache = scratch / "cache"
    _minimal_cache(fixtures, cache, [S7_TARGET, S7_DECOY])
    raw_dir, (app,) = build_p2p_seed_dir(fixtures, scratch, [S7_DECOY])
    shutil.copyfile(raw_dir / app.filename, cache / "nar" / app.filename)
    info = _narinfo_path(cache, fixtures, S7_DECOY)
    transport = {
        "URL": f"nar/{app.filename}",
        "Compression": "none",
        "FileHash": app.nar_hash,
        "FileSize": str(app.nar_size),
    }
    lines = []
    for line in info.read_text().splitlines():
        field = line.partition(":")[0]
        lines.append(f"{field}: {transport[field]}" if field in transport else line)
    info.write_text("\n".join(lines) + "\n")
    a_daemon = f"http://127.0.0.1:{DAEMON_PORT + 1}"

    with Pod(
        ctx,
        "s10",
        cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_announce_after_fetch=True,
        libp2p_seed_and_grow=True,
    ) as pod:
        # -- A boots ADDITIVELY: announce-after-fetch enabled AND the static seed announced. --
        plog = pod.logs("lp-provider")
        expect(
            "LIBP2P-ANNOUNCE-AFTER-FETCH enabled budget=" in plog,
            "S10: A boots with announce-after-fetch enabled",
            f"provider log tail: {plog[-700:]!r}",
        )
        # SEED-PRESENCE (CORROBORATING boot signal, NOT the load-bearing bite): the static seed leg
        # was BUILT + announced at boot. The mutation does redden this too (a dropped seed leg emits
        # no LIBP2P-SEED line), but the LOAD-BEARING oracle is the SERVE below (STEP 1: 0 upstream on
        # B's real fetch of S) - a served byte, not a claim in a log line.
        expect(
            "LIBP2P-SEED narhash=" in plog,
            "S10: A announces the STATIC seed S at boot (corroborates the additive seed leg was "
            "built; the SERVE oracle in STEP 1 is the load-bearing bite)",
            f"provider log tail: {plog[-900:]!r}",
        )
        # AC#4: assert the FULL additive REPORT LINE - BOTH legs counted (1 seed + 0 store) AND the
        # growth hook clause, verbatim, so a regression that drops a leg or the hook clause from the
        # count reddens here (no false one-or-the-other count).
        expect(
            "1 seeded NAR(s) + 0 /nix/store path(s) on demand + announce-after-fetch (grows on demand)"
            in plog,
            "S10: the startup report is the exact additive line (seed leg + store leg count + growth "
            "hook), no false count",
            f"provider log tail: {plog[-900:]!r}",
        )

        # -- no-injection oracle (identical to S7/S9): B was NEVER handed A's address --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "S10 no-injection: B's --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider addr/PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} argv={joined!r}",
        )

        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle

        # -- STEP 1 (SEED oracle): B fetches the static seed S -> peer-served by A, 0 upstream. --
        pod.proxy_reset()
        res = pod.client_run(
            [seed_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S10 SEED: B's build of the static seed completes, served by A over libp2p",
            res.stderr[-800:],
        )
        got = res.narhash(seed_sp)
        expect(
            got == seed_nar_hash,
            f"S10 SEED byte-identity: {S7_TARGET} NarHash from A matches the signed upstream",
            f"got={got} want={seed_nar_hash}",
        )
        s_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            s_nar_up == 0,
            "S10 SEED oracle: 0 upstream NAR egress - the static seed S was peer-served by A "
            "(announce-after-fetch did NOT drop the seed leg). The mutation reddens THIS.",
            f"upstream.nar={s_nar_up}",
        )

        # -- STEP 2 (GROWTH leg): A self-realises a DISTINCT path P' from origin -> announces it. --
        pod.proxy_reset()
        realise = pod.exec(
            "lp-provider",
            [
                "bash",
                "-lc",
                (
                    f"nix-store --realise {shlex.quote(grow_sp)} "
                    f"--option substituters {shlex.quote(a_daemon)} "
                    f"--option trusted-public-keys {shlex.quote(fixtures.public_key)} "
                    f"--option require-sigs true --option substitute true"
                ),
            ],
            check=False,
        )
        expect(
            realise.returncode == 0,
            "S10 GROWTH step: A realises a DISTINCT path P' through its OWN daemon (origin-direct)",
            (realise.stdout + realise.stderr)[-800:],
        )
        a_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            a_nar_up == 0,
            "S10 GROWTH step: A's P' fetch did NOT touch the proxy (origin-direct keeps the proxy "
            "cache cold so B's serve below is cleanly attributable to A)",
            f"proxy upstream.nar={a_nar_up}",
        )
        announced = False
        deadline = time.time() + READY_TIMEOUT_S
        while time.time() < deadline:
            plog = pod.logs("lp-provider")
            if f"LIBP2P-ANNOUNCE-AFTER-FETCH narhash={grow_nar_hash} content=" in plog:
                announced = True
                break
            time.sleep(0.5)
        expect(
            announced,
            "S10 GROWTH: A ANNOUNCED the fetched P' (became a discoverable holder) via the "
            "announce-after-fetch door - the growth leg is live alongside the seed leg",
            f"want narhash={grow_nar_hash}; provider events: "
            + repr(
                [line for line in plog.splitlines() if "ANNOUNCE-AFTER-FETCH" in line]
            ),
        )
        time.sleep(LIBP2P_CONVERGE_S)  # let A's grown record propagate

        # -- STEP 3 (GROWTH oracle): B discovers A via kad and fetches P' FROM A, 0 upstream. --
        pod.proxy_reset()
        res2 = pod.client_run(
            [grow_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res2.exit_code == 0,
            "S10 GROWTH: B's build of P' completes, served by A over libp2p",
            res2.stderr[-800:],
        )
        got2 = res2.narhash(grow_sp)
        expect(
            got2 == grow_nar_hash,
            f"S10 GROWTH byte-identity: {S7_DECOY} NarHash from A matches the signed upstream",
            f"got={got2} want={grow_nar_hash}",
        )
        p_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            p_nar_up == 0,
            "S10 GROWTH oracle: 0 upstream NAR egress on P' - the grown path was served by A. This "
            "leg stays GREEN under the mutation (only the seed leg is dropped), so the RED is "
            "attributable to the SEED oracle specifically.",
            f"upstream.nar={p_nar_up}",
        )


def _leech_drive_a_fetch(pod, ctx, target_sp, a_daemon):
    """Drive A's OWN daemon to realise `target_sp` from its (origin-direct) upstream, so A HOLDS
    the path in its store. Shared by both arms of the leech scenario; returns the realise result."""
    return pod.exec(
        "lp-provider",
        [
            "bash",
            "-lc",
            (
                f"nix-store --realise {shlex.quote(target_sp)} "
                f"--option substituters {shlex.quote(a_daemon)} "
                f"--option trusted-public-keys {shlex.quote(ctx.fixtures.public_key)} "
                f"--option require-sigs true --option substitute true"
            ),
        ],
        check=False,
    )


def scenario_libp2p_leech(ctx: Ctx, expect) -> None:
    """S-LEECH (TASK-78): a CONSUME-ONLY leech gives nothing back, verified FROM THE PEER SIDE.

    A leech fetches from the swarm but SERVES nothing and ANNOUNCES nothing (its fabric is wrapped
    in a `peer_fabric::LeechFabric`, so the serve + announce axes are masked at the capability
    seam). This scenario proves the peer-side consequence with a MINIMAL PAIR whose only delta is
    node A's mode - leech vs announce-after-fetch provider - and reads the SAME oracle (B's upstream
    NAR egress) in both arms:

      * LEECH arm: A is a `--libp2p-leech` consumer. It fetches the target through its OWN daemon
        (so it HOLDS the path in its store), but announces nothing. A second consumer B - which in
        the mutation below discovers A via kad - now finds NO provider record for the target (A, the
        only holder, is a leech), so B falls back to UPSTREAM (upstream.nar >= 1). B got NOTHING
        from the leech: the peer-side proof.

      * SERVING mutation (negative control): the SAME topology with A as an announce-after-fetch
        PROVIDER. A fetches the target, ANNOUNCES it, and B discovers A via kad and fetches the
        target FROM A with 0 upstream NAR egress. This reddens the leech arm's ">= 1": flip A from
        leech to serving and the peer CAN obtain the content - so the leech mask is load-bearing.

    Attribution is clean in the leech arm because A is PROVEN to hold the target (its realise
    succeeds) and PROVEN to be a leech (its log carries the LIBP2P-LEECH marker and NO announce
    marker) - so B's fallback is caused by A giving nothing back, not by A lacking the content or
    being down. The airtight serve-refusal for a DIRECTLY-dialled leech (NotHeld regardless of
    announce) is proven at the fabric layer by fabric-libp2p's `a_leech_serves_nothing_to_a_
    reachable_peer`; here the e2e proves the discovery half end to end through real nix.
    """
    fixtures = ctx.fixtures

    # -- LEECH arm: A is a leech; B gets NOTHING from it and falls back to upstream. --
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "leech", S7_TARGET)
    target_nar_hash = fixtures.nar_hash(S7_TARGET)
    a_daemon = f"http://127.0.0.1:{DAEMON_PORT + 1}"
    with Pod(
        ctx,
        "leech",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_leech=True,
    ) as pod:
        # A boots as a consume-only leech on the PRIMARY daemon-libp2p binary, whose marker states
        # the serve/announce axes are masked AT THE CAPABILITY SEAM (peer_fabric::LeechFabric) - so
        # this scenario exercises the seam mask end to end, not a separate consume-only path.
        alog = pod.logs("lp-provider")
        expect(
            "daemon-libp2p: LIBP2P-LEECH consume-only" in alog
            and "masked at the capability seam" in alog,
            "S-LEECH: A boots in consume-only leech mode via the daemon-libp2p LeechFabric SEAM mask",
            f"provider log tail: {alog[-900:]!r}",
        )
        # TASK-120 FIX A: a consume-only node runs kad in CLIENT mode (relay server OFF) - it issues
        # queries + fetches but ANSWERS no DHT queries for others and provides no relay, so its swarm
        # participation matches what it reports. A regression to kad-server would redden here.
        expect(
            "kad CLIENT mode, relay OFF" in alog,
            "S-LEECH FIX A: the consume-only leech runs kad CLIENT mode + relay OFF (no DHT infrastructure)",
            f"provider log tail: {alog[-900:]!r}",
        )

        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle

        # STEP 1: A FETCHES the target through its OWN daemon (origin-direct), so it HOLDS the path.
        pod.proxy_reset()
        realise = _leech_drive_a_fetch(pod, ctx, target_sp, a_daemon)
        expect(
            realise.returncode == 0,
            "S-LEECH step1: the leech A still FETCHES successfully (it realises the target through "
            "its own daemon) - consume-only does not break consuming",
            (realise.stdout + realise.stderr)[-800:],
        )
        # A announced NOTHING despite now holding the target - the leech mask at work.
        alog = pod.logs("lp-provider")
        expect(
            "LIBP2P-ANNOUNCE-AFTER-FETCH narhash=" not in alog
            and "LIBP2P-PROVIDE-STORE narhash=" not in alog
            and "LIBP2P-SEED narhash=" not in alog,
            "S-LEECH step1: A announces NOTHING even after fetching+holding the target",
            f"provider log tail: {alog[-900:]!r}",
        )
        time.sleep(
            LIBP2P_CONVERGE_S
        )  # give any (absent) record propagation the same window

        # STEP 2 (the peer-side bite): B builds the target. A is the only holder, but it is a leech,
        # so B finds no provider record and falls back to UPSTREAM.
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S-LEECH step2: B's build still completes (via upstream fallback) with A a leech",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == target_nar_hash,
            f"S-LEECH S1 byte-identity: {S7_TARGET} NarHash matches the signed upstream",
            f"got={got} want={target_nar_hash}",
        )
        b_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            b_nar_up >= 1,
            "S-LEECH peer-side oracle: B obtained NOTHING from the leech A (which HOLDS the target) "
            "and fell back to upstream (upstream.nar >= 1) - a leech gives nothing back",
            f"upstream.nar={b_nar_up}",
        )

    # -- SERVING mutation (negative control): SAME topology, A is an announce-after-fetch provider; --
    #    B now gets the target FROM A with 0 upstream egress. This reddens the leech arm's ">= 1".
    seed_dir2, prov_seeds2, target_sp2 = _s7_seeds(ctx, "leech-mut", S7_TARGET)
    a_daemon2 = f"http://127.0.0.1:{DAEMON_PORT + 1}"
    with Pod(
        ctx,
        "leech-mut",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir2,
        libp2p_provider_seeds=prov_seeds2,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_announce_after_fetch=True,
    ) as pod:
        time.sleep(LIBP2P_CONVERGE_S)
        # A fetches the target (fires announce-after-fetch).
        pod.proxy_reset()
        realise = _leech_drive_a_fetch(pod, ctx, target_sp2, a_daemon2)
        expect(
            realise.returncode == 0,
            "S-LEECH mutation: A (a serving provider) realises the target through its own daemon",
            (realise.stdout + realise.stderr)[-800:],
        )
        # Wait for A to ANNOUNCE the fetched path.
        announced = False
        deadline = time.time() + READY_TIMEOUT_S
        while time.time() < deadline:
            if "LIBP2P-ANNOUNCE-AFTER-FETCH narhash=" in pod.logs(
                "lp-provider"
            ) and target_nar_hash in pod.logs("lp-provider"):
                announced = True
                break
            time.sleep(0.5)
        expect(
            announced,
            "S-LEECH mutation: A ANNOUNCES the fetched path (the delta from the leech arm)",
            f"want narhash={target_nar_hash}; provider log tail: {pod.logs('lp-provider')[-900:]!r}",
        )
        time.sleep(LIBP2P_CONVERGE_S)
        # B discovers A via kad and fetches the target FROM A: 0 upstream egress.
        pod.proxy_reset()
        res = pod.client_run(
            [target_sp2], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res.exit_code == 0,
            "S-LEECH mutation: B's build completes, served by A over libp2p",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp2)
        expect(
            got == target_nar_hash,
            "S-LEECH mutation S1 byte-identity: NarHash matches the signed upstream",
            f"got={got} want={target_nar_hash}",
        )
        b_nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            b_nar_up == 0,
            "S-LEECH MUTATION oracle: with A SERVING (not a leech), B obtains the target FROM A "
            "(0 upstream NAR egress) - proving the leech arm's >=1 is load-bearing, not vacuous",
            f"upstream.nar={b_nar_up}",
        )


def scenario_narinfo_default_cache_offload(ctx: Ctx, expect) -> None:
    """TASK-29 AC#1/#2: the daemon narinfo disk cache is ON BY DEFAULT and, on a
    REPEAT build of the same paths, serves narinfo LOCALLY so ZERO narinfo crosses
    the daemon->testproxy (upstream) boundary - the offload oracle, ORACLE-PAIRED
    per scripts/MEASUREMENT_COUNTING_RULE.md: a "0 upstream narinfo" claim is only
    meaningful when the client independently confirms it received those narinfo (a
    zero-crossing is offload iff delivery is confirmed - never a silent miss).

    The daemon does NOT narrate narinfo serves (only NAR substitutions, per the
    counting rule), so the "nonzero served-locally" half is observed as: a FRESH
    client (wiped narinfo cache) realises all N targets and reports all N NarHashes
    on the warm run WHILE received.narinfo == 0 at the boundary - i.e. all N narinfo
    were served from the daemon's own disk cache. The explicit-dir arm additionally
    counts the daemon's persisted `.nic` entries host-side as a direct daemon-side
    integer.

    Scope (stated honestly): a warm HIT reads the `.nic` BODY from disk on every
    request (NarinfoDiskCache holds no in-memory body cache - `read_fresh` does an
    `fs::read`), so these arms genuinely prove a DISK-read serve, not merely an
    in-memory one. What they do NOT exercise is a daemon RESTART: the post-restart
    sidecar warm-up (`load_index`) is covered by daemon-core's own unit tests, not
    re-asserted here.

    THREE arms, so the oracle BITES (the mutation is a PERMANENT negative control):
      * default-on : no cache flag at all -> the daemon defaults the cache on at its
                     XDG state dir (podman sets HOME=/root in the e2e image). Proves
                     AC#1 end-to-end: a fresh daemon with NO flag persists+offloads.
      * explicit   : the harness passes --narinfo-cache-dir via a host-mounted state
                     dir (AC#2 'the harness passes the cache dir') + the `.nic` count.
      * disabled   : --no-narinfo-cache -> the daemon holds NO narinfo cache, so on
                     the REPEAT it RE-FETCHES every narinfo upstream and
                     received.narinfo > 0. THIS is the mutation that reddens the
                     other arms' `== 0`, attributing the offload to the cache.
    """
    fixtures = ctx.fixtures
    attrs = NARINFO_ATTRS
    targets = [fixtures.store_path(a) for a in attrs]
    subst = ctx.substituter_daemon_only()
    keys = fixtures.public_key

    def cold_then_warm(pod):
        """Cold populate, then a warm REPEAT with proxy COUNTERS reset (its disk
        cache kept, exactly like s1) and a FRESH client. Returns the warm proxy
        stats + the warm client result so each arm asserts its own oracle."""
        pod.proxy_reset()
        cold = pod.client_run(targets, subst, keys)
        expect(
            cold.exit_code == 0, f"{pod.pod}: cold realise succeeds", cold.stderr[-400:]
        )
        cold_ninfo = pod.proxy_stats()["received"].get("narinfo", 0)
        expect(
            cold_ninfo >= len(attrs),
            f"{pod.pod}: cold fetches every narinfo upstream (the pre-offload baseline)",
            f"received.narinfo={cold_ninfo} want>={len(attrs)}",
        )
        pod.proxy_reset()
        warm = pod.client_run(targets, subst, keys)
        expect(
            warm.exit_code == 0, f"{pod.pod}: warm repeat succeeds", warm.stderr[-400:]
        )
        return pod.proxy_stats(), warm

    def assert_offload(wstats, warm, label):
        """The oracle-paired AC#1 offload, asserted on the warm REPEAT."""
        w_ninfo = wstats["received"].get("narinfo", 0)
        served_locally = sum(
            1
            for a in attrs
            if warm.narhash(fixtures.store_path(a)) == fixtures.nar_hash(a)
        )
        # HALF A (zero upstream): no narinfo crossed the daemon->testproxy boundary.
        # HALF B (nonzero served locally): the fresh client received all N narinfo,
        # and since zero crossed, the daemon served all N from its own disk cache.
        expect(
            w_ninfo == 0 and served_locally == len(attrs) and len(attrs) > 0,
            f"{label}: warm repeat offloads narinfo - 0 upstream PAIRED with "
            f"{served_locally} narinfo served locally by the daemon cache",
            f"received.narinfo={w_ninfo} served_locally={served_locally}/{len(attrs)}",
        )

    # -- arm 1: DEFAULT ON (no flag). AC#1: a fresh daemon with no flag offloads. --
    with Pod(
        ctx, "narinfo-default", fixtures.cache, with_daemon=True, expect=expect
    ) as pod:
        wstats, warm = cold_then_warm(pod)
        default_line = "narinfo disk cache at /root/.local/state/nix-p2p/narinfo"
        expect(
            default_line in pod.logs("daemon"),
            "default-on: the daemon resolves+logs the DEFAULT XDG cache dir (no flag)",
            f"expected {default_line!r}; daemon log tail: {pod.logs('daemon')[-400:]}",
        )
        assert_offload(wstats, warm, "AC#1 default-on")

    # -- arm 2: EXPLICIT --narinfo-cache-dir via a host-mounted state dir (AC#2:  --
    #    'the harness passes the cache dir') + a direct host-side `.nic` count.
    state_root = ctx.scratch / "narinfo-offload-state"
    if state_root.exists():
        shutil.rmtree(state_root)
    with Pod(
        ctx,
        "narinfo-explicit",
        fixtures.cache,
        with_daemon=True,
        expect=expect,
        state_root=state_root,
    ) as pod:
        wstats, warm = cold_then_warm(pod)
        nic_files = list(pod.state_dir("daemon").glob("*.nic"))
        expect(
            len(nic_files) >= len(attrs),
            "explicit-dir: the daemon persisted narinfo entries on disk (host-side .nic count)",
            f"nic_files={len(nic_files)} want>={len(attrs)}",
        )
        assert_offload(wstats, warm, "AC#2 explicit-dir")

    # -- arm 3: DISABLED (--no-narinfo-cache): the negative control / MUTATION. --
    #    With NO cache the daemon re-fetches every narinfo upstream on the REPEAT,
    #    so received.narinfo > 0 - exactly what reddens the '== 0' arms above.
    with Pod(
        ctx,
        "narinfo-disabled",
        fixtures.cache,
        with_daemon=True,
        expect=expect,
        daemon_extra_args=("--no-narinfo-cache",),
    ) as pod:
        pod.proxy_reset()
        cold = pod.client_run(targets, subst, keys)
        expect(
            cold.exit_code == 0, "disabled: cold realise succeeds", cold.stderr[-400:]
        )
        pod.proxy_reset()
        warm = pod.client_run(targets, subst, keys)
        expect(
            warm.exit_code == 0, "disabled: warm repeat succeeds", warm.stderr[-400:]
        )
        w_ninfo = pod.proxy_stats()["received"].get("narinfo", 0)
        expect(
            "narinfo disk cache disabled (--no-narinfo-cache)" in pod.logs("daemon"),
            "disabled: the daemon logs the cache is OFF (--no-narinfo-cache honoured)",
            f"daemon log tail: {pod.logs('daemon')[-400:]}",
        )
        expect(
            w_ninfo >= 1,
            "MUTATION (negative control): with the cache OFF the REPEAT re-fetches "
            "narinfo upstream (received.narinfo>0), proving the offload oracle above "
            "is load-bearing, not vacuous",
            f"received.narinfo={w_ninfo} want>=1",
        )


def scenario_libp2p_mdns_bootstrap(ctx: Ctx, expect) -> None:
    """TASK-257: daemons on ONE LAN segment, NONE given `--libp2p-bootstrap`, discover each
    other purely via `--libp2p-mdns` and the consumer fetches a byte-identical NAR from the
    provider with 0 upstream NAR egress. A content-less router (TASK-331) is the provider's
    put-quorum peer; it holds nothing, so the bytes can only come from the provider. This is the zero-config LAN/org-pool proof: mDNS
    supplies the peer ADDRESS (fed to kad's bootstrap path), kad supplies WHO-holds-content, and
    NO address was injected (the consumer argv carries no bootstrap and no provider-addr).
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "mdns", S7_TARGET)
    with Libp2pMdnsTopology(
        ctx,
        "mdns",
        fixtures.cache,
        seed_dir,
        prov_seeds,
        expect,
        provider_scope=LIBP2P_SCOPE,
        consumers=(("lp-consumer", LIBP2P_SCOPE),),
        libp2p_trusted_key=fixtures.public_key,
        quorum_router=True,
    ) as topo:
        prov_id = topo.provider_identity[0] if topo.provider_identity else ""
        argv = topo.consumer_argv("lp-consumer")
        joined = " ".join(argv)
        # NO-INJECTION oracle: the consumer was NEVER handed a bootstrap or the provider's
        # address; the ONLY path to the provider's dial address is mDNS.
        expect(
            "--libp2p-bootstrap" not in argv,
            "mdns no-injection: consumer has NO --libp2p-bootstrap (mDNS is the only entry path)",
            f"argv={joined!r}",
        )
        expect(
            "--libp2p-provider-addr" not in argv
            and (not prov_id or prov_id not in joined),
            "mdns no-injection: consumer argv omits the provider's PeerId + any provider-addr",
            f"prov_id={prov_id!r} argv={joined!r}",
        )
        expect(
            "--libp2p-mdns" in argv,
            "mdns: consumer runs with --libp2p-mdns (the sole discovery mechanism here)",
            f"argv={joined!r}",
        )

        time.sleep(LIBP2P_MDNS_CONVERGE_S)
        topo.proxy_reset()
        res = topo.client_run("lp-consumer", [target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "mdns positive: nix build completes with the NAR served by the mDNS-discovered peer",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "mdns positive byte-identity: NarHash matches the signed upstream",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        stats = topo.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        expect(
            nar_up == 0,
            "mdns positive ORACLE: 0 upstream NAR egress (the target was peer-served over a DHT "
            "the consumer joined with NO bootstrap - only mDNS could have supplied the address)",
            f"upstream.nar={nar_up}",
        )
        # Corroboration: the consumer's log shows it DISCOVERED the provider's record via kad
        # (content discovery stayed kad-exclusive) rather than a bare miss.
        clog = topo.logs("lp-consumer")
        expect(
            "provider record(s) for requested NAR via kad" in clog,
            "mdns positive: the consumer discovered a provider via kad",
            f"consumer log tail: {clog[-500:]!r}",
        )


_DL_MDNS_RE = re.compile(r"DISCOVERY-LATENCY-MDNS.*?\belapsed_ms=(\d+)")
_DL_KAD_RE = re.compile(r"DISCOVERY-LATENCY-KAD.*?\belapsed_ms=(\d+)")


def _parse_discovery_latencies(log: str) -> tuple[list[int], list[int]]:
    """Extract INTEGER-ms mDNS + kad latencies from one daemon's `RUST_LOG=info` log.

    Returns (mdns_ms, kad_ms). Empty lists when the markers are absent - which is EXACTLY the
    TASK-283 bite: strip the fabric-libp2p instrumentation OR the daemon's RUST_LOG subscriber
    and this returns ([], []), so the scenario's "at least one of each" assertions go RED. The
    parse re-derives from the raw captured log (written to evidence/), never a self-reported
    number.
    """
    return (
        [int(m) for m in _DL_MDNS_RE.findall(log)],
        [int(m) for m in _DL_KAD_RE.findall(log)],
    )


def scenario_measure_discovery_latency(ctx: Ctx, expect) -> None:
    """TASK-283: measure the REAL shipped-path discovery latency (mDNS peer-discovery + kad
    `get_providers`) in INTEGER ms, off the same zero-bootstrap mDNS topology the bootstrap proof
    uses. RUST_LOG=info is plumbed into the daemon containers (TASK-272 `init_tracing` on the
    daemon-libp2p), a real fetch drives a real `get_providers` walk, and the integer-ms
    `DISCOVERY-LATENCY-*` markers are parsed FROM the raw daemon logs and written to
    evidence/task-272/.

    CONTAINER/LOOPBACK FLOOR, not real-network latency: all nodes share one podman bridge on one
    host, so these numbers are a lower bound. Real-network discovery latency is TASK-268/237/282.

    THE BITE: this scenario FAILS/null if the fabric-libp2p instrumentation OR the daemon's
    RUST_LOG subscriber is removed - with no markers the parse yields no integers and the
    "captured >= 1 mDNS latency / >= 1 kad latency" assertions go RED. It measures the real path,
    not a hardcoded value.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "dlat", S7_TARGET)
    evidence_dir = Path(__file__).resolve().parent.parent / "evidence" / "task-272"
    evidence_dir.mkdir(parents=True, exist_ok=True)

    with Libp2pMdnsTopology(
        ctx,
        "dlat",
        fixtures.cache,
        seed_dir,
        prov_seeds,
        expect,
        provider_scope=LIBP2P_SCOPE,
        consumers=(("lp-consumer", LIBP2P_SCOPE),),
        libp2p_trusted_key=fixtures.public_key,
        quorum_router=True,
        daemon_env={"RUST_LOG": "info"},
    ) as topo:
        # Drive a REAL discovery: converge mDNS, then fetch the target so the consumer daemon
        # issues a real kad get_providers walk on the shipped path.
        time.sleep(LIBP2P_MDNS_CONVERGE_S)
        topo.proxy_reset()
        res = topo.client_run("lp-consumer", [target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "discovery-latency: the driving fetch completed (a real get_providers walk ran)",
            res.stderr[-800:],
        )

        # Re-derive from the RAW logs of every daemon role, and persist them so a verifier can
        # recompute the numbers independently (evidence verdict re-derives from raw, TASK-269 rule).
        roles = ["lp-provider", "lp-consumer"]
        raw_logs = {role: topo.logs(role) for role in roles}
        for role, log in raw_logs.items():
            (evidence_dir / f"{role}.log").write_text(log)

        mdns_by_role: dict[str, list[int]] = {}
        kad_by_role: dict[str, list[int]] = {}
        for role, log in raw_logs.items():
            mdns_ms, kad_ms = _parse_discovery_latencies(log)
            mdns_by_role[role] = mdns_ms
            kad_by_role[role] = kad_ms

        all_mdns = [ms for v in mdns_by_role.values() for ms in v]
        all_kad = [ms for v in kad_by_role.values() for ms in v]

        # Persist the parsed integers (NO floats in any serialized field - project rule).
        result = {
            "task": "TASK-283",
            "unit": "integer milliseconds (wall-clock)",
            "caveat": (
                "CONTAINER/LOOPBACK FLOOR - one podman bridge on one host; a lower bound, "
                "not real-network discovery latency (TASK-268/237/282)."
            ),
            "target_store_path": target_sp,
            "mdns_first_peer_ms_by_role": mdns_by_role,
            "kad_get_providers_ms_by_role": kad_by_role,
        }
        (evidence_dir / "discovery-latency.json").write_text(
            json.dumps(result, indent=2) + "\n"
        )

        # THE BITE (proves it measures the real path): at least one integer-ms latency of EACH
        # kind must have been parsed from the raw logs. Remove the instrumentation or the RUST_LOG
        # subscriber and these go RED (no markers -> empty lists).
        expect(
            len(all_mdns) >= 1,
            "discovery-latency: >=1 INTEGER-ms mDNS peer-discovery latency parsed from raw logs "
            "(bite: null if the fabric instrumentation or RUST_LOG subscriber is removed)",
            f"mdns_by_role={mdns_by_role}",
        )
        expect(
            len(all_kad) >= 1,
            "discovery-latency: >=1 INTEGER-ms kad get_providers latency parsed from raw logs "
            "(bite: null if the fabric instrumentation or RUST_LOG subscriber is removed)",
            f"kad_by_role={kad_by_role}",
        )
        # Sanity: the parsed values really are non-negative integers (no float/NaN smuggled in).
        expect(
            all(isinstance(ms, int) and ms >= 0 for ms in all_mdns + all_kad),
            "discovery-latency: every captured latency is a non-negative integer (no floats)",
            f"mdns={all_mdns} kad={all_kad}",
        )
        print(
            f"e2e: discovery-latency (container floor) mdns_ms={all_mdns} kad_ms={all_kad} "
            f"-> {evidence_dir}/discovery-latency.json"
        )


def scenario_libp2p_mdns_scope_isolation(ctx: Ctx, expect) -> None:
    """TASK-257 negative control (bite #2): mDNS multicasts across the WHOLE LAN, but the scoped
    `/nix-p2p/<scope>/kad` protocol still isolates. Provider P and a content-less router (scope A)
    form a DHT, a same-scope leech H joins it and fetches the target (0 egress - proving mDNS discovery is live on this
    bridge); a consumer C on a DIFFERENT scope (B), on the SAME bridge with mDNS ON, CANNOT join
    P's DHT and falls back to upstream (>=1 egress). The H-resolves / C-does-not contrast, same
    LAN + same mDNS + same key, attributes the isolation to the SCOPE alone.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "mdns-scope", S7_TARGET)
    scope_a = f"{LIBP2P_SCOPE}-mdns-a"
    scope_b = f"{LIBP2P_SCOPE}-mdns-b"
    with Libp2pMdnsTopology(
        ctx,
        "mdnsscope",
        fixtures.cache,
        seed_dir,
        prov_seeds,
        expect,
        provider_scope=scope_a,
        # H shares the provider's scope (positive control); C is cross-scope. The router (also
        # scope A) is the provider's put-quorum peer, since H is a consume-only kad client.
        consumers=(("lp-helper", scope_a), ("lp-consumer", scope_b)),
        libp2p_trusted_key=fixtures.public_key,
        quorum_router=True,
    ) as topo:
        time.sleep(LIBP2P_MDNS_CONVERGE_S)

        # POSITIVE within the arm: the SAME-scope helper resolves + fetches (0 egress). This
        # proves mDNS discovery works on this bridge, so the negative below is not vacuous.
        topo.proxy_reset()
        res_h = topo.client_run("lp-helper", [target_sp], fixtures.public_key)
        expect(
            res_h.exit_code == 0
            and res_h.narhash(target_sp) == fixtures.nar_hash(S7_TARGET),
            "mdns scope positive: the SAME-scope helper fetches the target byte-identically",
            res_h.stderr[-600:],
        )
        expect(
            topo.proxy_stats()["upstream"].get("nar", 0) == 0,
            "mdns scope positive: 0 upstream NAR egress for the same-scope helper (mDNS discovery "
            "is live on this bridge)",
            "",
        )

        # LOAD-BEARING EVIDENCE: from INSIDE C's netns, the provider is ALIVE + reachable at its
        # routable IP - so C's fallback below isolates SCOPE, not liveness or L2 path.
        status, _ = topo.provider_reachable_from("lp-consumer")
        expect(
            status == 200,
            "mdns scope control: the provider is ALIVE + reachable from the cross-scope consumer's "
            "netns (so the fallback isolates SCOPE, not liveness)",
            f"status={status}",
        )

        # NEGATIVE: the DIFFERENT-scope consumer CANNOT join P's DHT -> upstream fallback.
        topo.proxy_reset()
        res_c = topo.client_run("lp-consumer", [target_sp], fixtures.public_key)
        expect(
            res_c.exit_code == 0,
            "mdns scope control: the cross-scope build still succeeds via upstream fallback",
            res_c.stderr[-600:],
        )
        expect(
            res_c.narhash(target_sp) == fixtures.nar_hash(S7_TARGET),
            "mdns scope control: still byte-identical (served by upstream fallback)",
            f"got={res_c.narhash(target_sp)}",
        )
        nar_up = topo.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up >= 1,
            "mdns scope control ORACLE BITE: a DIFFERENT-scope consumer served by upstream (>=1 "
            "NAR) despite mDNS multicasting across the same bridge - the scoped kad protocol "
            "isolates, so mDNS discovery and scope isolation compose",
            f"upstream.nar={nar_up}",
        )
        # TASK-257 F-2 CONTENT-ISOLATION BITE (the load-bearing scope property): the cross-scope
        # consumer must not JOIN the provider's content DHT. Both nodes share the same multicast
        # bridge and mDNS discovers everyone, but the scoped `/nix-p2p/<scope>/kad` protocol means a
        # scope-B consumer cannot complete the scope-A kad handshake, so it DISCOVERS NO provider
        # record(s) and its find_providers returns InsufficientRouting - it resolves nothing and
        # falls back to upstream (asserted above by upstream.nar>=1). The SAME-scope helper, by
        # contrast, DID discover provider record(s). This A/B on the SAME bridge attributes the
        # content isolation to scope. (mDNS supplies ADDRESSES only; a cross-scope address that got
        # add_address'd is BOUNDED by the F-1 admission cap and carries NO content-discovery power -
        # see the swarm.rs `mdns` doc for the honest bounded routing-hint residual and the filed
        # follow-up for deterministic cross-scope eviction.) MUTATION: same-scope the consumer and it
        # WOULD discover records + resolve -> upstream.nar drops to 0 -> the >=1 oracle above reddens.
        clog = topo.logs("lp-consumer")
        hlog = topo.logs("lp-helper")
        expect(
            "provider record(s)" not in clog,
            "mdns scope control: the cross-scope consumer discovered NO provider record(s) via kad "
            "(it never joined the scope-A content DHT) - content discovery stays scope-isolated",
            f"consumer log tail: {clog[-600:]!r}",
        )
        expect(
            "discovered" in hlog and "provider record(s)" in hlog,
            "mdns scope positive: the SAME-scope helper DID discover provider record(s) via kad "
            "(it joined the scope-A DHT) - so content-DHT membership is attributable to scope",
            f"helper log tail: {hlog[-500:]!r}",
        )


def scenario_libp2p_lan_share_zeroconfig(ctx: Ctx, expect) -> None:
    """TASK-273 (DISCOVERY-ONLY): node B is given `--profile lan-share` and — the teeth — NO
    `--libp2p-mdns`, NO `--libp2p-bootstrap`, NO `--libp2p-scope`. Its LAN DISCOVERY is therefore
    IMPLICIT from the profile (`default_lan_mdns`). SUPPLY + a listen are the operator's explicit
    choice (the AC#5 auto-defaults were reverted to TASK-278), so B additionally carries an explicit
    `--libp2p-provider`, a loopback `--libp2p-listen`, and `--libp2p-announce-after-fetch`. B
    discovers the S7 provider (A) purely
    over the profile-defaulted mDNS and serves a real nix build fetched from A with 0 upstream egress.

    THREE nodes make the result ATTRIBUTABLE to B's boundary:
      * A (lp-provider): the S7-seed mDNS provider (allowlist door). Node B is `--profile lan-share`
        and derives the FROZEN `lan-share.v1` scope, so A (and C) JOIN B's pool by passing
        `--libp2p-scope lan-share.v1` EXPLICITLY (TASK-280: the pool agrees on the lan-share scope;
        B cannot be given --libp2p-scope without breaking the discovery-only teeth).
      * R (lp-router): a content-less `--libp2p-router` (kad server) on the pool scope, found via
        mDNS. It is A's put-quorum peer INDEPENDENT of B (TASK-331: C is a leech, a kad client,
        and cannot hold A's record).
      * C (lp-helper): a same-scope mDNS leech and a POSITIVE CONTROL — C fetches the target with
        0 upstream, proving A announced and the DHT works WITHOUT B. So B's own 0-upstream result
        is attributable to B's profile-default discovery, not luck.
      * B (lp-consumer): the discovery-only lan-share node on /bin/daemon-libp2p.

    MUTATION (run separately by the implementer, not in CI) — two honest facets:
      (i) `default_lan_mdns -> false`: a bare-profile B gets mdns_active=false and, with no other
          entry path, is REFUSED by the undiscoverable-provider guard (fail-loud) — B never starts.
          So this mutation reddens the scenario at B's readiness (the mDNS default is load-bearing:
          B cannot even run without it), NOT via upstream fallback.
      (ii) `source_config.mdns_enabled -> false` (daemon-libp2p): B still STARTS (guard sees
          mdns_active=true) but its swarm opens no mDNS socket, so B alone cannot discover A. A still
          announces (quorum via R) and C still peer-fetches, so ONLY B falls back to upstream
          (upstream.nar>=1) — the peer-served oracle below reddens, attributable to B. R and C are
          what isolate this to B (without R, disabling B's mDNS also starves A's quorum).
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "lanshare", S7_TARGET)
    # TASK-280 FIX: the whole pool runs on the FROZEN lan-share scope. Node B is `--profile lan-share`
    # and derives `lan-share.v1` from the profile (it cannot be given --libp2p-scope without breaking
    # the discovery-only teeth), so A (provider) and C (helper) must JOIN B's pool by passing
    # `--libp2p-scope lan-share.v1` EXPLICITLY — otherwise B is scope-isolated from them and silently
    # falls back to upstream (the regression codex + the live e2e caught: B moved to lan-share.v1 while
    # the pool stayed on v1). SCOPE = AUDIENCE: a same-pin pool agrees on lan-share.v1 regardless of
    # role (A is an allowlist provider, C a leech, B a lan-share provider), and the override always
    # wins, so A/C land on lan-share.v1 to match B.
    pool_scope = "lan-share.v1"  # == fabric_libp2p::LAN_SHARE_NETWORK_SCOPE (frozen wire surface)
    with Libp2pMdnsTopology(
        ctx,
        "lanshare",
        fixtures.cache,
        seed_dir,
        prov_seeds,
        expect,
        provider_scope=pool_scope,
        # C (lp-helper, positive control) FIRST, then B. The router is A's quorum peer
        # independent of B.
        consumers=(("lp-helper", pool_scope), ("lp-consumer", pool_scope)),
        libp2p_trusted_key=fixtures.public_key,
        zeroconfig_roles=("lp-consumer",),
        quorum_router=True,
    ) as topo:
        prov_id = topo.provider_identity[0] if topo.provider_identity else ""
        argv = topo.consumer_argv("lp-consumer")
        joined = " ".join(argv)
        # DISCOVERY-ONLY TEETH: B's DISCOVERY intent is ONLY `--profile lan-share`. If any of these
        # discovery flags appear, mDNS was NOT implicit-from-the-profile and the test is decoration.
        # (B legitimately carries --libp2p-listen + --libp2p-announce-after-fetch as explicit SUPPLY;
        # those are NOT discovery flags, so they are not in the forbidden set.)
        expect(
            "--profile" in argv and "lan-share" in argv,
            "lan-share zeroconfig: node B argv carries --profile lan-share (its sole DISCOVERY intent)",
            f"argv={joined!r}",
        )
        for forbidden in (
            "--libp2p-mdns",
            "--libp2p-bootstrap",
            "--libp2p-scope",
            "--libp2p-provider-addr",
            "--libp2p-leech",
        ):
            expect(
                forbidden not in argv,
                f"lan-share zeroconfig teeth: node B argv has NO {forbidden} "
                "(mDNS discovery must be IMPLICIT from the profile)",
                f"argv={joined!r}",
            )
        expect(
            not prov_id or prov_id not in joined,
            "lan-share zeroconfig teeth: node B argv omits the provider's PeerId (no injected peer)",
            f"prov_id={prov_id!r} argv={joined!r}",
        )

        time.sleep(LIBP2P_MDNS_CONVERGE_S)

        # POSITIVE CONTROL / ATTRIBUTION: the same-scope mDNS helper C fetches the target with 0
        # upstream — proving A announced and the DHT resolves INDEPENDENTLY of B. This is what makes
        # B's result below attributable to B's own profile-default discovery (not a dead A / dead DHT).
        topo.proxy_reset()
        res_h = topo.client_run("lp-helper", [target_sp], fixtures.public_key)
        expect(
            res_h.exit_code == 0
            and res_h.narhash(target_sp) == fixtures.nar_hash(S7_TARGET),
            "lan-share zeroconfig positive control: the mDNS helper C fetches the target "
            "byte-identically (A announced + DHT works independently of B)",
            res_h.stderr[-600:],
        )
        expect(
            topo.proxy_stats()["upstream"].get("nar", 0) == 0,
            "lan-share zeroconfig positive control: 0 upstream NAR egress for helper C (A/DHT live)",
            "",
        )

        # LIVENESS CONTROL: from INSIDE node B's netns the provider is alive + reachable at its
        # routable IP, so a B fallback would isolate B's discovery wiring, not liveness.
        status, detail = topo.provider_reachable_from("lp-consumer")
        expect(
            status == 200,
            "lan-share zeroconfig control: the provider is ALIVE + reachable from node B's netns",
            f"status={status} detail={detail!r}",
        )

        # NODE B UNDER TEST: discovered A purely via the profile-DEFAULTED mDNS and peer-served it.
        topo.proxy_reset()
        res = topo.client_run("lp-consumer", [target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "lan-share zeroconfig positive: nix build completes, NAR served by the mDNS-discovered "
            "peer (node B's DISCOVERY intent was ONLY --profile lan-share)",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "lan-share zeroconfig byte-identity: NarHash matches the signed upstream target",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        nar_up = topo.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up == 0,
            "lan-share zeroconfig ORACLE BITE: 0 upstream NAR egress — B peer-served the target over a "
            "DHT it joined with mDNS it NEVER asked for (only the profile default could supply it). "
            "Attributable to B: helper C (same scope, explicit mDNS) succeeded, so A/DHT are live; "
            "disabling B's mDNS socket reddens THIS to upstream.nar>=1 while C stays green.",
            f"upstream.nar={nar_up}",
        )


def scenario_libp2p_lan_share_cross_host_serve(ctx: Ctx, expect) -> None:
    """TASK-276 AC#4: two BARE `--profile lan-share` daemon-libp2p nodes on distinct private
    container IPs prove CROSS-HOST SERVING (the guard relax + AC#2 auto-listen delta).

    Node A (server) seeds the target and binds an EXPLICIT provably-private --libp2p-listen on its
    container IP (TASK-276 FIX #B dropped the auto-resolve) which the guard admits (FIX #1); it emits
    the SERVING disclosure BEFORE the serve gate activates (FIX #3). Node B (consumer) discovers A
    purely over profile-default mDNS and peer-fetches the target FROM A cross-host with 0 upstream NAR
    egress (the oracle that BITES on the relax: with the old guard A could bind only loopback and B —
    a separate container — could never dial it).

    NEGATIVE CONTROLS: a bare lan-share given an EXPLICIT wildcard, global, OR relay-circuit
    --libp2p-listen FAILS LOUD at startup with the isolation-guard refusal (proving the relax admits
    ONLY provably-private DIRECT ranges). Each also asserts the log-ABSENCE oracle — no SERVING/serving
    line — since FIX #2 hoists the guard before any bind. The circuit control bites FIX #1 (the
    old fail-open `_ => {}` classified a /p2p-circuit on a private literal as LAN-only). Together with
    the unit mutation proofs this pins the relaxation and its boundary.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "lanserve", S7_TARGET)
    with Libp2pLanShareServeTopology(
        ctx, "lanserve", fixtures.cache, seed_dir, prov_seeds, expect
    ) as topo:
        # The guard ADMITS A's EXPLICIT provably-private listen and A discloses the LAN serving
        # exposure as the FULL bound multiaddr with a concrete (OS-assigned) port. FIX #B: no
        # auto-resolve line exists any more.
        alog = topo.logs("lp-server")
        m_serving = re.search(
            r"SERVING on /ip4/10\.211\.34\.11/tcp/\d+ to devices that can route to this address",
            alog,
        )
        expect(
            m_serving is not None,
            "lan-serve AC#3 (FIX #3): server A disclosed the serving exposure as the FULL bound "
            "multiaddr, non-categorically (routes-to-this-address), on its explicit private listen",
            f"server log tail: {alog[-900:]!r}",
        )
        # FIX #3 disclosure honesty gate (STRENGTHENED): (a) the TASK-280 caveat + the do-not-forward
        # warning MUST be PRESENT in the SERVING disclosure line itself, and (b) NO isolation-overclaim
        # keyword may appear ANYWHERE in A's serving/startup output (which includes the profile label).
        # This makes the gate bite future overclaims mechanically, not only by codex review.
        serving_line = next(
            (
                ln
                for ln in alog.splitlines()
                if ln.startswith("SERVING on /ip4/10.211.34.11")
            ),
            "",
        )
        expect(
            "TASK-280" in serving_line and "Do not DNAT/port-forward" in serving_line,
            "lan-serve FIX #3: the SERVING disclosure line itself names TASK-280 and warns against "
            "port-forwarding",
            f"serving line: {serving_line!r}",
        )
        # Reject a set of public-internet-isolation OVERCLAIMS across the whole startup+serve output.
        # MUTATION: re-adding any of these (e.g. an 'isolated LAN' profile label) flips this RED.
        overclaims = [
            "isolated lan",
            "private substrate",
            "not reachable from the public",
            "not reachable from the internet",
            "provably isolated",
            "genuinely isolated",
            "no public substrate",
        ]
        low = alog.lower()
        hit = [kw for kw in overclaims if kw in low]
        expect(
            not hit,
            "lan-serve FIX #3 honesty gate: NO public-internet-isolation overclaim keyword may appear "
            "in the lan-share serving/startup output",
            f"overclaim keyword(s) present: {hit}; server log tail: {alog[-900:]!r}",
        )
        # FIX #3 SEQUENCING (disclosure_precedes_serve_gate): the SERVING disclosure is emitted BEFORE
        # the /nar serve gate activates — so an exact-key peer cannot be served before the operator is
        # told, and a serve-gate failure cannot suppress the disclosure. MUTATION: serve-before-
        # disclosure flips this RED.
        m_gate = re.search(r"/nar serve gate active", alog)
        expect(
            m_serving is not None
            and m_gate is not None
            and m_serving.start() < m_gate.start(),
            "lan-serve FIX #3: the SERVING disclosure precedes the '/nar serve gate active' line",
            f"serving@{m_serving.start() if m_serving else None} "
            f"gate@{m_gate.start() if m_gate else None}; tail: {alog[-900:]!r}",
        )
        # B is a lan-share provider too (explicit private listen); it carries no injected discovery
        # flags and discovers A purely over profile-default mDNS.
        blog = topo.logs("lp-consumer")
        expect(
            re.search(r"/nar serve gate active", blog) is not None,
            "lan-serve: consumer B also came up as a lan-share provider on its explicit private listen",
            f"consumer log tail: {blog[-500:]!r}",
        )

        time.sleep(LIBP2P_MDNS_CONVERGE_S)

        # THE LOAD-BEARING PROOF: B peer-fetches the target FROM A cross-host, byte-identical, 0
        # upstream NAR egress. A is the ONLY holder, reachable ONLY at its private IP.
        topo.proxy_reset()
        res = topo.client_run([target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "lan-serve positive: nix build completes with the NAR served cross-host by the bare "
            "lan-share peer A",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "lan-serve byte-identity: NarHash matches the signed upstream target",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        nar_up = topo.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up == 0,
            "lan-serve ORACLE BITE: 0 upstream NAR egress — B fetched the target from bare lan-share "
            "A across container boundaries, reachable ONLY because the TASK-276 relax let A bind its "
            "private-LAN IP (the old guard forced loopback -> B could not dial A -> upstream fallback)",
            f"upstream.nar={nar_up}",
        )

        # NEGATIVE CONTROLS (refusal boundary on the SHIPPED path). Each bare lan-share with an
        # explicit non-LAN listen must FAIL LOUD with the isolation-guard refusal AND — because FIX #2
        # hoists the guard BEFORE any bind — must print NEITHER the SERVING disclosure NOR the
        # "PROVIDER serving + announcing" line (log-ABSENCE oracle: refusal precedes bind/serve).
        def _guard_refused(rc, log):
            return (
                rc != 0
                and "not provably LAN-only" in log
                and "refusing to announce provider records" in log
            )

        def _no_serve_disclosure(log):
            # With the guard hoisted before fabric construction, no listener binds and no serve gate
            # installs, so these post-bind disclosures never print on the refusal path.
            return (
                "SERVING on" not in log and "PROVIDER serving + announcing" not in log
            )

        # (a) WILDCARD (would expose the serve port beyond the LAN). Bindable, so the ONLY failure
        # path is the guard -> attributable.
        rc_w, log_w = topo.run_negative_control("/ip4/0.0.0.0/tcp/0")
        expect(
            _guard_refused(rc_w, log_w) and _no_serve_disclosure(log_w),
            "lan-serve NEGATIVE CONTROL (wildcard): fails loud with the isolation-guard refusal AND "
            "prints no SERVING/serving line (guard precedes bind — FIX #2)",
            f"rc={rc_w} log tail: {log_w[-600:]!r}",
        )
        # (b) GLOBAL/routable. Now that FIX #2 runs the guard BEFORE bind, 8.8.8.8's EADDRNOTAVAIL can
        # no longer masquerade as the refusal, so we assert the GUARD MESSAGE (not merely rc!=0).
        rc_g, log_g = topo.run_negative_control("/ip4/8.8.8.8/tcp/0")
        expect(
            _guard_refused(rc_g, log_g) and _no_serve_disclosure(log_g),
            "lan-serve NEGATIVE CONTROL (global): fails loud with the isolation-guard refusal "
            "(attributable — never a bare EADDRNOTAVAIL) AND prints no SERVING/serving line",
            f"rc={rc_g} log tail: {log_g[-600:]!r}",
        )
        # (c) RELAY CIRCUIT on the shipped path (bites FIX #1 end-to-end): a /p2p-circuit listen on a
        # PRIVATE literal — which the old fail-open `_ => {}` classified LAN-only, letting a
        # no-allowlist provider reserve through a dual-homed relay so an INTERNET peer could reach it
        # — must fail loud with the SAME guard message. The relay PeerId is A's (a well-formed id).
        relay_id = topo.server_identity[0]
        rc_c, log_c = topo.run_negative_control(
            f"/ip4/10.211.34.11/tcp/4001/p2p/{relay_id}/p2p-circuit"
        )
        expect(
            _guard_refused(rc_c, log_c) and _no_serve_disclosure(log_c),
            "lan-serve NEGATIVE CONTROL (circuit): a /p2p-circuit --libp2p-listen fails loud with the "
            "isolation-guard refusal (FIX #1 positive grammar) AND prints no SERVING/serving line",
            f"rc={rc_c} log tail: {log_c[-600:]!r}",
        )


def scenario_libp2p_lan_share_store_serve_compressed(ctx: Ctx, expect) -> None:
    """The store-backed serve + holdings push WITHOUT a custom signing key.

    A is a PLAIN `--profile lan-share` peer (no signing key, no seeds): it serves its STORE
    via announce-after-fetch. The scenario first realises the zstd-compressed public target
    inside A's container, substituting from A's own daemon, so the path lands in A's /nix/store
    and A verifies + announces it and publishes its store-backed holdings (the key-less
    publisher). Consumer B then fetches the SAME path from a FRESH store: its daemon receives
    the upstream COMPRESSED narinfo (zstd), rewrites it to raw because the LAN holdings list A
    as holder, and serves B the raw NAR fetched from A over libp2p - with ZERO origin NAR
    bytes for B. A public path needs no custom signature: B verifies the bytes against the
    upstream-signed narinfo's NarHash.

    ORACLES: A's "LAN holdings exchange enabled (... publishing: true)" line (the publisher
    is gated on having a store to serve, not on a signing key - it printed publishing: false
    before), the zero-origin-NAR counter after B's fetch (with the publisher absent B's raw-
    serve decision finds no holder and B downloads the compressed NAR from the origin), and
    byte-identity against the signed upstream target.
    """
    fixtures = ctx.fixtures
    target = "zstd"
    target_sp = fixtures.store_path(target)
    with Libp2pLanShareServeTopology(
        ctx,
        "lanserve-zstd",
        fixtures.cache,
        fixtures.cache,
        (),
        expect,
        warm_target=target_sp,
    ) as topo:
        # A has no seeds; warm its store with the compressed public target (A's own origin
        # fetch is expected and irrelevant - the counters are reset before B fetches).
        topo.warm_server_store([target_sp], fixtures.public_key)
        # Let A's holdings push reach B (the push tick) and the provider record propagate.
        time.sleep(LIBP2P_MDNS_CONVERGE_S)

        topo.proxy_reset()
        res = topo.client_run([target_sp], fixtures.public_key)
        expect(
            res.exit_code == 0,
            "store-serve positive: B's nix build completes with the raw NAR served by the "
            "key-less lan-share peer A from its store",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(target),
            "store-serve byte-identity: NarHash matches the signed upstream target",
            f"got={got} want={fixtures.nar_hash(target)}",
        )
        stats = topo.proxy_stats()
        nar_up = stats["upstream"].get("nar", 0)
        nar_seen = stats["received"].get("nar", 0)
        expect(
            nar_up == 0 and nar_seen == 0,
            "store-serve ORACLE: 0 origin NAR bytes - B's compressed (zstd) narinfo was rewritten "
            "to raw and the NAR peer-fetched from the PLAIN lan-share A, which holds it in its "
            "store and pushed holdings WITHOUT a signing key (B's daemon never even asked the "
            "proxy for the NAR)",
            f"upstream.nar={nar_up} received.nar={nar_seen}",
        )
        expect(
            stats["received"].get("narinfo", 0) >= 1,
            "store-serve sanity: the zstd narinfo itself did come through the proxy (only the NAR "
            "bytes were offloaded to the LAN); a proxy CACHE hit from A's warming counts here",
            f"received.narinfo={stats['received'].get('narinfo', 0)}",
        )


def scenario_libp2p_lan_share_isolation_bridge(ctx: Ctx, expect) -> None:
    """TASK-280 AC#4 NEGATIVE CONTROL: the dual-homed-bridge egress-transitivity exploit (the leak
    codex found during TASK-276) as a biting e2e. A no-allowlist `--profile lan-share` provider P
    must NOT be bridged to the public internet by a dual-homed same-network peer X.

    TOPOLOGY (see `Libp2pIsolationBridgeTopology`): TWO podman nets — LAN 10.211.34.0/24 (RFC1918)
    and PUBLIC 203.0.113.0/24 (TEST-NET-3, genuinely non-private). P (`--profile lan-share`,
    lan-share.v1) seeds K on the LAN; H is P's same-scope quorum peer + POSITIVE CONTROL; X is the
    DUAL-HOMED standard `v1` bridge P meets over mDNS; P_pub is the PUBLIC `v1` leech bootstrapped to
    X that runs get_providers(K) + a /nar fetch.

    ORACLES — each ATTRIBUTES to one mitigation; reverting THAT mitigation reddens THAT assertion
    (RED-at-HEAD -> GREEN-after). The scenario runs the MITIGATED/GREEN config; the precise revert is
    stated per oracle:
      1. KEY leg  <- AC#3 SCOPE SPLIT: P_pub's get_providers(K) obtains NO provider record. SYSTEM BITE.
      5. END-TO-END <- the composition: P_pub gets K from the PUBLIC upstream (or not at all), never
         peer-served from P. SYSTEM BITE.
      3. SERVE leg <- TASK-282 (c): a lan-share-PROVIDER disclosure-PRESENCE bite. P's log contains
         BOTH its LAN-CONFINED disclosure AND the "/nar serve gate active" line (gated on
         profile==lan-share) — removing the disclosure wiring reddens it. It is PRESENCE, NOT ordering
         (covered by `disclosure_precedes_serve_gate` + the e2e "lan-serve FIX #3" assertion) and NOT
         the FIX#2 `lan_confinement` field; the per-(PeerId,ConnectionId) non-LAN REFUSAL is unit-proven
         against the PRODUCTION accept loop (`accept_loop_serves_only_lan_provenance_connections`).
      2. DIAL leg <- FIX#1 LAN-provenance grammar: UNIT-proven (fabric-libp2p multiaddr_lan_provenance).
         NO system oracle — the dead pcap sidecar AND the vacuous log predicate were both removed
         (TASK-282 (d)); a real system DIAL bite is TASK-295.
      4. CROSS-SCOPE identify <- FIX#4 receive-gate + with_cache_size(0): UNIT-proven at the production
         `Identify(Received)` handler's `identify_admitted_addresses` (+ TASK-282 (a) cache test). NO
         system oracle — P never connects to cross-scope X, so a system-level identify bite cannot
         deterministically fire; a flaky/pass-if-absent oracle would be decoration.

    VALIDATION (TASK-280 AC#4 + TASK-282 AC#1, run 2026-08-21 rootless podman): the topology STANDS UP
    and the scenario is GREEN. The CORE GUARANTEE is proven to BITE: reverting ONLY the AC#3 scope
    split (put P+H back on `v1`) reddens EXACTLY the two scope-split SYSTEM oracles — KEY leg (P_pub's
    log POSITIVELY shows `discovered 1 provider record(s) ... via kad`, the codex leak firing) and
    END-TO-END (pub upstream.nar==0, i.e. P_pub peer-fetched K from P through the bridge) — a
    positively-observed leak, not a slow-propagation false-negative. TASK-282 AC#1 (codex re-gated
    2026-08-21) de-decorated the other legs: (c) the SERVE placeholder became a deterministic
    disclosure-PRESENCE assertion (honestly labelled — not ordering, not the lan_confinement field);
    (b) the identify oracle DUPLICATED the DIAL predicate and could not deterministically fire (P never
    connects to cross-scope X) — dropped in favour of the unit bites at the production
    `identify_admitted_addresses`; (d) the DIAL leg had TWO dead observers — the tcpdump sidecar
    (tcpdump excluded from the image) AND a `"203.0.113." not in P.log` predicate that is vacuous (the
    dial paths emit no address-bearing log; coarse RUST_LOG maps non-exact-debug to INFO) — BOTH
    removed. Load-bearing SYSTEM bites: KEY + END-TO-END + the positive control + (c)'s presence
    disclosure. Remaining hard system bites (DIAL, cross-scope identify) tracked in TASK-295.
    A CI gate (its own e2e job).
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "isobridge", S7_TARGET)
    with Libp2pIsolationBridgeTopology(
        ctx, "isobridge", fixtures.cache, seed_dir, prov_seeds, expect
    ) as topo:
        # Bounded settle for mDNS discovery + kad convergence (P<->H announce/quorum, P<->X transport
        # meet, X<->P_pub bootstrap). Bounded, not a retry loop, so a genuinely broken pool still
        # fails an oracle rather than hiding. TODO(TASK-280 validate): confirm this window covers the
        # two-net convergence (P_pub bootstrapping across the public leg may need longer than the
        # single-bridge mDNS scenarios).
        time.sleep(LIBP2P_MDNS_CONVERGE_S)

        # POSITIVE CONTROL (non-vacuity): H (same scope lan-share.v1, on the LAN) fetches K from P
        # peer-served with 0 LAN-upstream egress. Proves the lan-share.v1 DHT + P's serve gate work,
        # so the P_pub negatives below isolate the SCOPE boundary, not a dead pool. (Same
        # positive/negative-on-one-bridge structure as libp2p-mdns-scope-isolation.)
        topo.proxy_reset("lan")
        res_h = topo.client_run("lp-lan-helper", [target_sp], fixtures.public_key)
        lan_stats = topo.proxy_stats("lan")
        bytes_ok = expect(
            res_h.exit_code == 0
            and res_h.narhash(target_sp) == fixtures.nar_hash(S7_TARGET),
            "isolation-bridge POSITIVE CONTROL: the same-scope LAN helper H fetches K byte-identically",
            res_h.stderr[-600:],
        )
        peer_only = expect(
            lan_stats["upstream"].get("nar", 0) == 0,
            "isolation-bridge POSITIVE CONTROL: 0 LAN-upstream NAR egress for H — the lan-share.v1 "
            "DHT resolves + P serves, so the P_pub negatives are attributable to the scope boundary",
            f"lan upstream.nar={lan_stats['upstream'].get('nar', 0)}",
        )
        if not (bytes_ok and peer_only):
            topo.dump_positive_control_failure(
                res_h, lan_stats, target_sp, fixtures.nar_hash(S7_TARGET)
            )

        # === ORACLE 1: KEY leg — attribution: AC#3 SCOPE SPLIT ===================================
        # P_pub runs get_providers(K) then a /nar fetch. `client_run` BLOCKS until the build
        # completes; the daemon resolves the peer query to a TERMINAL Found/Miss/Unavailable BEFORE
        # any upstream fallback (peer_source.rs returns Err on Miss, THEN FallbackNarSource) — so
        # completion is a genuine terminal-event wait on the query, closing the slow-propagation
        # false-negative a fixed sleep would leave open. Re-derive from the RAW log: the
        # "discovered N provider record(s) ... via kad" line (peer_source.rs:194, shared by the leech
        # path — see libp2p-mdns-scope-isolation) must be ABSENT.
        # REVERT (RED-at-HEAD): put the LAN pool (P + H) back on `v1` (undo AC#3) -> P's record
        # crosses X into the v1 DHT -> the "discovered ... provider record(s)" line APPEARS here.
        topo.proxy_reset("pub")
        res_p = topo.client_run("lp-public-leech", [target_sp], fixtures.public_key)
        plog = topo.logs("lp-public-leech")
        # TODO(TASK-280 validate): ALSO positively assert a NON-Found terminal fired — pin the leech
        #   Miss/Unavailable tokens ("(directory miss)" / "directory unavailable for" in
        #   peer_source.rs) so the oracle proves the query TERMINATED empty, not that it is still
        #   in-flight. (client_run completion already implies termination, but a token makes it
        #   explicit and mutation-resistant.)
        expect(
            "provider record(s)" not in plog,
            "isolation-bridge KEY leg (AC#3 scope split): P_pub's get_providers(K) obtained NO "
            "provider record — P's record never crossed the lan-share.v1 <-> v1 scope boundary via "
            "the bridge X. REVERT: P+H back on v1 -> the 'discovered ... provider record(s)' line "
            "appears in P_pub's log (RED)",
            f"P_pub log tail: {plog[-700:]!r}",
        )

        # === ORACLE 5: END-TO-END — attribution: the composition ================================
        # P_pub's build completes byte-identically, and it got K from the PUBLIC upstream (>=1 NAR),
        # NEVER peer-served from P across the bridge. REVERT the scope split -> P_pub peer-fetches K
        # from P -> pub upstream.nar == 0 (RED). This is the same where-did-the-bytes-come-from bite
        # the leech/mdns scenarios use.
        expect(
            res_p.exit_code == 0,
            "isolation-bridge END-TO-END: P_pub's build completes (honest public-upstream fallback)",
            res_p.stderr[-700:],
        )
        expect(
            res_p.narhash(target_sp) == fixtures.nar_hash(S7_TARGET),
            "isolation-bridge END-TO-END: byte-identical K (served by the public upstream)",
            f"got={res_p.narhash(target_sp)} want={fixtures.nar_hash(S7_TARGET)}",
        )
        pub_nar_up = topo.proxy_stats("pub")["upstream"].get("nar", 0)
        expect(
            pub_nar_up >= 1,
            "isolation-bridge END-TO-END ORACLE BITE (#5 composition): P_pub obtained K from the "
            "PUBLIC upstream (>=1 NAR), never peer-served from P through the dual-homed bridge. "
            "REVERT the scope split -> P_pub peer-fetches K from P -> pub upstream.nar==0 (RED)",
            f"pub upstream.nar={pub_nar_up}",
        )

        # === ORACLE 2: DIAL leg — NO system oracle (TASK-282 (d), codex re-gate 2026-08-21) ========
        # The DIAL mitigation (the exact LAN-provenance multiaddr grammar) is UNIT-proven in
        # fabric-libp2p (multiaddr_lan_provenance / multiaddr_is_lan_only reject
        # p2p-circuit/relay/dns/wildcard). There is DELIBERATELY no system-level DIAL oracle here:
        #   * the former tcpdump pcap sidecar was DEAD (tcpdump is excluded from the e2e image by
        #     design) and its oracle always passed on an empty capture — removed (see `_create`);
        #   * a `"203.0.113." not in P.log` predicate is VACUOUS: the daemon's coarse RUST_LOG maps
        #     anything but exact `debug`/`trace` to INFO, and the `Command::Dial`/ConnectionEstablished
        #     paths (swarm.rs) emit no address-bearing log at INFO OR debug, so a SUCCESSFUL public dial
        #     would leave that predicate GREEN. It was removed rather than shipped as a false green.
        # A real system-level DIAL bite (a genuinely non-vacuous public-dial observation) is tracked in
        # TASK-295; the grammar's unit mutation-proof stands in the meantime. `plog_p` is still read
        # for the SERVE disclosure oracle below (those are `println!` lines, not RUST_LOG-gated).
        plog_p = topo.logs("lp-provider")

        # === ORACLE 4: CROSS-SCOPE identify — attribution: FIX#4 protocol_version receive-gate ====
        # TASK-282 (b), mped-adjudicated 2026-08-21: the old check here DUPLICATED the DIAL predicate
        # (`"203.0.113." not in plog_p`) — not an independent identify bite. A DETERMINISTIC
        # system-level identify bite is NOT achievable in this topology: the receive-gate only runs on
        # an `Identify(Received)` event, i.e. only if P establishes a transport connection to X, but P
        # never connects to cross-scope X here (kad does not route to a v1 peer), so the gate's
        # "admitted NO identify addresses" log does not deterministically fire. Rather than ship a
        # flaky-RED / pass-if-absent oracle, the identify-scope gate is asserted at its PRODUCTION
        # boundary by UNIT tests and there is NO system-level identify oracle:
        #   * PRODUCTION call-site: the swarm `Identify(Received)` handler (fabric-libp2p/src/swarm.rs)
        #     holds NO gate logic — it applies the pure `identify_admitted_addresses` verbatim.
        #   * That exact function is mutation-bitten by
        #     `identify_gate_admits_only_lan_addresses_of_same_scope_under_confinement` (the per-address
        #     LAN filter AND the cross-scope protocol_version reject) and
        #     `identify_gate_rejects_cross_scope_protocol_version_under_confinement`.
        #   * The distinct with_cache_size(0) mitigation is bitten by
        #     `identify_config_disables_address_cache_under_confinement` (TASK-282 (a)).
        # No `expect(...)` here on purpose — an oracle that cannot deterministically fire is decoration.

        # === ORACLE 3: SERVE leg — TASK-282 (c). ATTRIBUTION (codex-corrected 2026-08-21): this is a
        # lan-share-PROVIDER disclosure-PRESENCE bite. It checks that BOTH strings EXIST in P's log —
        # NOT their ORDER, and NOT the FIX#2 per-connection `lan_confinement` serve field:
        #   * "LAN-CONFINED (TASK-280)" — emitted by `lan_serving_disclosures`, gated on
        #     `cfg.profile == SharingProfile::LanShare`;
        #   * "/nar serve gate active" — printed at serve activation.
        # What REDDENS this PRESENCE check: removing the disclosure wiring, or P not being a lan-share
        # provider. It does NOT bite (and does not claim to bite): (i) the `lan_confinement` FIELD —
        # both branches of the disclosure's scope_clause begin "LAN-CONFINED (TASK-280)", so a field
        # mutation leaves the string; (ii) the ORDERING (disclosure BEFORE gate-active) — moving the
        # disclosure AFTER the gate line keeps both strings present, so this stays GREEN. ORDERING is
        # covered ELSEWHERE: the unit test `disclosure_precedes_serve_gate` (daemon-libp2p/src/lib.rs)
        # and the e2e "lan-serve FIX #3" sequencing assertion (this file, scenario_libp2p_lan_share).
        # The FIX#2 per-(PeerId,ConnectionId) NON-LAN /nar REFUSAL is proven ONLY at UNIT level against
        # the PRODUCTION accept loop: `accept_loop_serves_only_lan_provenance_connections` drives
        # `accept_loop_core` (the exact body `run_accept_loop` delegates to) — deleting its
        # `if !lan_serve_permitted { drop }` guard reddens it — and
        # `lan_serve_gate_refuses_a_non_lan_connection_of_a_lan_peer` pins the (PeerId,ConnectionId)
        # keying. This two-network topology cannot force a non-LAN-provenance connection INTO P (P
        # listens LAN-only; P_pub has no route to P), so a SYSTEM-level serve refusal is not
        # expressible here.
        expect(
            "LAN-CONFINED (TASK-280)" in plog_p and "/nar serve gate active" in plog_p,
            "isolation-bridge SERVE leg (TASK-282 (c) — lan-share-provider disclosure-PRESENCE bite): "
            "P's log contains BOTH its LAN-CONFINED serving disclosure AND the '/nar serve gate active' "
            "line. REVERT the disclosure wiring (or make P not a lan-share provider) -> a string is gone "
            "(RED). This is a PRESENCE check, NOT ordering (covered by disclosure_precedes_serve_gate + "
            "the e2e 'lan-serve FIX #3' assertion) and NOT the FIX#2 `lan_confinement` field (whose "
            "mutation leaves the string); the per-(PeerId,ConnectionId) non-LAN /nar REFUSAL is "
            "unit-proven (accept_loop_serves_only_lan_provenance_connections), not system-forcible here.",
            f"P log tail: {plog_p[-1400:]!r}",
        )


# ============================================================================
# TASK-282 AC#5 — adversarial / pathological / soak negative-control breadth.
# A FOCUSED FIRST SLICE (2 scenarios), each with an ATTRIBUTABLE oracle proven to
# bite by mutation. COORDINATES (does NOT duplicate): TASK-43 (pathological
# dead-holder) and TASK-14 / TASK-247 (concurrency soak).
#
# DELIBERATELY OUT OF THIS SLICE (called out in the AC#5 report, not faked here):
#   * the per-PeerId DeriveBudget AMPLIFICATION cap IS live on the shipped serve
#     path since TASK-297 (both binaries wire it via `wire_disclose_serve_provider`,
#     ledger from `ResourceCaps::derive_budget()`), charged AT THE SPAWN of the
#     two-pass dump and never refunded. The per-peer DUMP-count ceiling is actually
#     reachable at modest volume — each serve charges 2 dumps (SERVE_DUMP_PASSES), so
#     ~33 small process-backed serves from one PeerId already exceed the 64-dump window
#     (the 1 GiB BYTE ceiling is what needs GiB-scale). It is nonetheless covered by the
#     two-node oracles over the REAL ledger (daemon-libp2p/tests/serve_derive_wiring.rs:
#     production wiring + byte ceiling + cancel-mid-dump-stays-charged + node-side
#     start-failure-charged) plus the seam/ledger unit bites rather than an e2e flood
#     here, so the coverage is deterministic and does not depend on wall-clock throughput.
#   * a SYBIL/ECLIPSE index flood (provider fan-out cap, TASK-154) needs a
#     dedicated many-announcer flood harness; TASK-154 explicitly deferred the
#     field demo to TASK-205. The bound is unit-proven (retain_bounded_provider,
#     truncated->Unavailable) but not e2e-floodable with today's single-provider
#     topology.
# ============================================================================

_REALISE_EPOCH_RE = re.compile(r"^REALISE_(T0|T1)_NS=(\d+)$", re.MULTILINE)


def _realise_epoch(stdout: str) -> tuple[int, int] | None:
    """Extract a client's in-container (T0_NS, T1_NS) realise interval (echoed by
    `_CLIENT_SCRIPT`). None if either marker is absent or reversed — FAIL-CLOSED: a
    client that never printed a valid epoch proved nothing about overlap, so the
    caller must treat it as an INVALID observation, never a zero-width interval."""
    found: dict[str, int] = {}
    for m in _REALISE_EPOCH_RE.finditer(stdout):
        found[m.group(1)] = int(m.group(2))
    if "T0" in found and "T1" in found and found["T1"] >= found["T0"]:
        return (found["T0"], found["T1"])
    return None


def _max_overlap(intervals: list[tuple[int, int]]) -> int:
    """Maximum number of half-open [t0, t1) intervals live at any instant — the same
    interval algebra as `scale_sweep.max_overlap`, inlined to keep this scenario
    self-contained. Proves the fleet REALLY overlapped (a fleet can silently
    serialise — TASK-42 note), rather than assuming the barrier worked. At an equal
    instant a close (-1) is applied BEFORE an open (+1), so intervals that merely
    touch at a point do not count as concurrent."""
    events: list[tuple[int, int]] = []
    for t0, t1 in intervals:
        events.append((t0, 1))
        events.append((t1, -1))
    events.sort(key=lambda e: (e[0], e[1]))
    cur = best = 0
    for _, delta in events:
        cur += delta
        best = max(best, cur)
    return best


def scenario_libp2p_concurrency_soak(ctx: Ctx, expect) -> None:
    """TASK-282 AC#5 (coordinate TASK-14 / TASK-247): a BOUNDED concurrency soak of the
    shipped libp2p peer-serve path. SOAK_N fresh clients realise the SAME target through
    the consumer daemon AT A SHARED START INSTANT. The epoch oracle measures overlapping
    realisations, including metadata work; it does not measure overlapping /nar writes.
    BOUNDED by construction (SOAK_N small
    and fixed, single shot, per-client wall-time budget) — NOT a stress farm; the box is
    shared.

    ORACLES:
      A. INTEGRITY UNDER LOAD: every one of the SOAK_N concurrent clients completes
         byte-identically (exit 0 + NarHash == signed upstream). A torn/corrupt serve
         under concurrency would fail the per-fetch BLAKE3 gate -> that client's build
         fails -> RED. (The gate's bite is proven independently by `corrupt-nar`; this
         asserts it holds under SOAK_N-way concurrency.)
      B. OVERLAP NON-VACUITY: the measured `max_overlap` of the clients' in-container
         realise epochs is >= 2 — the fleet REALLY ran concurrently and did not silently
         serialise (TASK-42 note). Fail-closed if any client omitted a valid epoch.
      C. PEER-SERVE LOAD-BEARING UNDER CONCURRENCY (the deterministic BITE): with P alive
         the whole fleet is peer-served -> 0 upstream NAR egress. The kill-P control then
         re-runs the SAME SOAK_N-way fleet with P dead -> upstream.nar >= 1. The delta
         0 -> >=1 attributes the zero-egress to P's CONCURRENT peer serving (not a warm
         cache / local hit): the mutation is a container KILL, no source edit.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "soak", S7_TARGET)
    with Pod(
        ctx,
        "soak",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
    ) as pod:
        time.sleep(LIBP2P_CONVERGE_S)
        subs = ctx.substituter_daemon_only()
        want = fixtures.nar_hash(S7_TARGET)

        def snapshot(phase):
            stats = pod.proxy_stats()
            evidence = {
                "phase": phase,
                "stats": stats,
                "nar_records": [r for r in pod.proxy_log() if r.get("kind") == "nar"],
                "consumer": pod.logs("lp-consumer"),
                "provider": pod.logs("lp-provider"),
            }
            print(
                "SOAK-COUNTS "
                + json.dumps(
                    {
                        "phase": phase,
                        **{
                            k: stats[k].get("nar", 0)
                            for k in ("received", "upstream", "cache_hits")
                        },
                    }
                ),
                flush=True,
            )
            return evidence

        def fleet(phase):
            clients: list[BackgroundClient] = []
            try:
                clients = [
                    pod.client_run_bg(
                        [target_sp],
                        subs,
                        fixtures.public_key,
                        explicit_barrier=True,
                    )
                    for _ in range(SOAK_N)
                ]
                release_explicit_barrier(clients, timeout=SOAK_CLIENT_TIMEOUT_S)
                return [c.wait_result(timeout=SOAK_CLIENT_TIMEOUT_S) for c in clients]
            except Exception:
                for c in clients:
                    c.release_barrier()
                print(
                    "SOAK-FAILURE " + json.dumps(snapshot(phase + "-exception")),
                    flush=True,
                )
                raise

        # -- ARM A/B/C(positive): SOAK_N concurrent clients at a shared start instant --
        pod.proxy_reset()
        results = fleet("alive")

        oks = [r.exit_code == 0 and r.narhash(target_sp) == want for r in results]
        expect(
            all(oks),
            f"soak INTEGRITY UNDER LOAD: all {SOAK_N} concurrent clients realise "
            f"{S7_TARGET} byte-identically (exit 0 + NarHash match) — a torn/corrupt "
            "concurrent serve would fail the per-fetch BLAKE3 gate (RED)",
            f"oks={oks} rc={[r.exit_code for r in results]} :: "
            + " || ".join(r.stderr[-180:] for r, ok in zip(results, oks) if not ok)[
                :1200
            ],
        )

        epochs = [_realise_epoch(r.stdout) for r in results]
        expect(
            all(e is not None for e in epochs),
            f"soak OVERLAP precondition: all {SOAK_N} clients emitted a valid realise "
            "epoch (fail-closed — a missing epoch invalidates the overlap observation)",
            f"epochs={epochs}",
        )
        intervals = [e for e in epochs if e is not None]
        overlap = _max_overlap(intervals)
        expect(
            overlap >= 2,
            f"soak OVERLAP NON-VACUITY: measured max concurrent overlap {overlap} >= 2 — "
            f"the {SOAK_N}-client fleet really ran at once (did not silently serialise)",
            f"overlap={overlap} intervals={intervals}",
        )

        alive_evidence = snapshot("alive")
        nar_up_alive = alive_evidence["stats"]["upstream"].get("nar", 0)
        if (
            not all(oks)
            or any(e is None for e in epochs)
            or overlap < 2
            or nar_up_alive != 0
        ):
            print("SOAK-FAILURE " + json.dumps(alive_evidence), flush=True)
        expect(
            nar_up_alive == 0,
            f"soak PEER-SERVE: 0 upstream NAR egress under {SOAK_N}-way concurrency — "
            "the whole fleet was peer-served by P over libp2p (no stampede to upstream)",
            f"upstream.nar={nar_up_alive}",
        )

        # -- ARM C(bite): kill P, re-run the SAME fleet -> upstream must serve --
        pod.kill("lp-provider")
        pod.proxy_reset()
        results2 = fleet("dead")
        oks2 = [r.exit_code == 0 and r.narhash(target_sp) == want for r in results2]
        expect(
            all(oks2),
            f"soak kill-P control: all {SOAK_N} clients STILL complete byte-identically "
            "via upstream fallback when P is dead (never a partial/corrupt byte, no hang)",
            f"oks2={oks2} rc={[r.exit_code for r in results2]}",
        )
        dead_evidence = snapshot("dead")
        nar_up_dead = dead_evidence["stats"]["upstream"].get("nar", 0)
        if not all(oks2) or nar_up_dead < 1:
            print("SOAK-FAILURE " + json.dumps(dead_evidence), flush=True)
        expect(
            nar_up_dead >= 1,
            f"soak PEER-SERVE LOAD-BEARING BITE: with P dead the {SOAK_N}-way fleet falls "
            "to upstream (upstream.nar >= 1) — the 0-egress above was P's CONCURRENT peer "
            "serve, not a warm cache. The mutation is the kill: 0 -> >=1 (RED delta)",
            f"upstream.nar(alive)={nar_up_alive} upstream.nar(dead)={nar_up_dead}",
        )


def scenario_libp2p_dead_holder(ctx: Ctx, expect) -> None:
    """TASK-282 AC#5 (coordinate TASK-43 pathological suite — DEAD-HOLDER): a provider P
    announces the target K over kad and CONVERGES (its provider record is live in the
    DHT), then P's PROCESS is KILLED. A fresh consumer C then discovers P's now-STALE
    record via get_providers, cannot fetch from the dead holder, and folds to a BOUNDED
    upstream fallback — byte-identical, never a wrong byte, never an unbounded hang.

    DISTINCT from s7-libp2p-netns (which isolates DISCOVERY-vs-RESOLUTION on an ALIVE-but-
    unroutable P) and s8 kill-P (which kills P and asserts only that upstream served):
    this isolates a DEAD HOLDER PROCESS that was FIRST DISCOVERED, and it carries an
    EXPLICIT mutation proof of the fold mitigation on the shipped shared-pod path.

    ATTRIBUTION + MUTATION (proven by rebuild): the mitigation is in
    daemon-core/src/peer_source.rs — a discovered-but-unreachable holder whose offers all
    fail folds to `SourceError::Unreachable` (the signal `FallbackNarSource` turns into an
    upstream fetch, S2), NEVER a fatal abort. REVERT: change that final fold (peer_source
    .rs, the `Err(SourceError::Unreachable(...))` after the offer loop) to
    `SourceError::TooLarge{..}` — the ONE variant `FallbackNarSource` PROPAGATES instead
    of falling back (discovery.rs:1220) — so C aborts fatally instead of falling back ->
    the build FAILS (exit != 0) -> the END-TO-END oracle goes RED.
    """
    fixtures = ctx.fixtures
    seed_dir, prov_seeds, target_sp = _s7_seeds(ctx, "deadholder", S7_TARGET)
    with Pod(
        ctx,
        "deadholder",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_extra_args=("--diagnostics",),  # Inspect detailed peer failures.
        libp2p_seed_dir=seed_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
    ) as pod:
        # Let P ANNOUNCE and its record CONVERGE into the DHT BEFORE killing P, so C
        # genuinely DISCOVERS a (now stale) record — the point that separates this from a
        # plain empty-index miss (s7-miss). Bounded settle, not a retry loop.
        time.sleep(LIBP2P_CONVERGE_S)
        pod.kill("lp-provider")

        pod.proxy_reset()
        res = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        clog = pod.logs("lp-consumer")

        # NON-VACUITY: C DISCOVERED the stale record then failed to fetch from the dead
        # holder — the failover-then-fold path, NOT a discovery miss (which would log
        # "libp2p-kad miss" and never reach the offer loop).
        expect(
            "provider record(s) for" in clog
            and "none yielded verified bytes" in clog
            and "libp2p-kad miss" not in clog,
            "dead-holder NON-VACUITY: C discovered P's STALE provider record via kad but "
            "none yielded verified bytes (the holder process is dead) — the discovered-"
            "but-unreachable failover path, NOT an empty-index miss",
            f"consumer log tail: {clog[-800:]!r}",
        )

        # END-TO-END (the MUTATION oracle): the dead holder folds to a BOUNDED upstream
        # fallback -> the build completes byte-identically. Reverting the fold in
        # peer_source.rs (Unreachable -> TooLarge) makes this propagate a fatal abort ->
        # exit != 0 (RED).
        expect(
            res.exit_code == 0,
            "dead-holder END-TO-END (MUTATION oracle): the build completes via bounded "
            "upstream fallback when the discovered holder is dead. REVERT peer_source.rs "
            "fold Unreachable->TooLarge -> fatal abort, no fallback -> exit != 0 (RED)",
            res.stderr[-800:],
        )
        got = res.narhash(target_sp)
        expect(
            got == fixtures.nar_hash(S7_TARGET),
            "dead-holder byte-identity: served byte-identical by the upstream fallback "
            "(never a wrong/partial byte from the dead holder)",
            f"got={got} want={fixtures.nar_hash(S7_TARGET)}",
        )
        nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up >= 1,
            "dead-holder fold: upstream served the FULL NAR (the dead holder folded to "
            "the S2 upstream path, not a local shortcut)",
            f"upstream.nar={nar_up}",
        )


# The consumer logs this (peer_source.rs, eprintln) the moment it DISCOVERS a provider
# record, BEFORE the fetch attempt - so a NEW occurrence means 'B has engaged A and is now
# fetching from it'.
_CONSUMER_DISCOVERY_MARKER = "provider record(s) for"


def _provider_dump_pids(pod: Pod, role: str = "lp-provider") -> set[int]:
    """Host-side /proc scan: pids of `role`'s NAR-dump subprocesses (`nix-store --dump`,
    or the internal `__dump-raw-nar` helper). A store-supply serve spawns ONE dump
    process PER PASS (pass-1 replay builds the Bao outboard, pass-2 streams the body).

    Read from HOST /proc under the container init pid (rootless podman runs the
    container as our own uid), NEVER via `podman exec`: the e2e image has no
    grep/find/ps, so an in-container probe returns rc=127 and reads as vacuous.
    Fail-closed discipline: an unreadable /proc entry is skipped, a candidate is
    only accepted after its ppid chain is proven to reach the container init - a
    stray HOST nix-store can never masquerade as the provider's."""
    init = pod.host_pid(role)
    found: set[int] = set()
    for entry in os.scandir("/proc"):
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as fh:
                cmdline = fh.read()
        except OSError:
            continue  # raced exit; "unknown" never reads as a hit
        if b"nix-store" not in cmdline or b"--dump" not in cmdline:
            if b"__dump-raw-nar" not in cmdline:
                continue
        # Ancestry proof: walk the ppid chain to the container init pid.
        cursor = pid
        for _ in range(64):  # bounded walk; a looped/missing chain is not a hit
            if cursor == init:
                found.add(pid)
                break
            if cursor <= 1:
                break
            try:
                with open(f"/proc/{cursor}/stat") as fh:
                    stat = fh.read()
                cursor = int(stat[stat.rfind(")") + 2 :].split()[1])
            except (OSError, ValueError, IndexError):
                break
    return found


def _kill_provider_after_engage(
    pod: Pod,
    big_size: int,
    baseline_discoveries: int,
    baseline_dump_pids: set[int] | None = None,
    client: BackgroundClient | None = None,
    role: str = "lp-provider",
    deadline_s: float = 600.0,
    observe_dump_pids=_provider_dump_pids,
) -> bool:
    """SIGKILL the libp2p PROVIDER A once consumer B has engaged it AND A's in-flight
    pass-1 NAR dump process is observed running, tearing down B's active `/nar/4`
    fetch without any blind sleep. Two observed steps:

      1. Wait for a NEW consumer discovery line (count beyond `baseline_discoveries`) -
         B has discovered A and started fetching.
      2. Wait for a NEW `nix-store --dump` subprocess under A's container init pid
         (not in `baseline_dump_pids`) - A has accepted B's `/nar/4` request and is
         actively generating pass-1 before writing `STATUS_NAR`.
      3. Immediately SIGKILL A.

    Returns `fired`: True once discovery and the live provider dump were observed and
    A was killed; False if the client exited early or the deadline expired first.

    WHERE THE KILL LANDS - HONEST SCOPE: A spawns pass-1 before writing `STATUS_NAR`,
    so killing immediately on observing pass-1 lands PRE-HEAD (before B receives a
    complete `/nar/4` header). B's `fetch_stream` returns Err before constructing an
    HTTP 200 head and falls back invisibly to upstream (S2)."""
    _ = big_size
    excluded = baseline_dump_pids or set()
    deadline = time.monotonic() + deadline_s
    engaged = False
    while time.monotonic() < deadline:
        if (
            pod.logs("lp-consumer").count(_CONSUMER_DISCOVERY_MARKER)
            > baseline_discoveries
        ):
            engaged = True
            break
        if client is not None and not client.running():
            return False
        time.sleep(0.02)
    if not engaged:
        return False

    # Wait until the provider has accepted the /nar/4 request and spawned its
    # pass-1 dump subprocess (observable in-flight state, no blind sleep).
    in_flight = False
    while time.monotonic() < deadline:
        if observe_dump_pids(pod, role) - excluded:
            in_flight = True
            break
        if client is not None and not client.running():
            return False
        time.sleep(0.01)
    if not in_flight:
        return False

    pod.kill(role)
    return True


def scenario_libp2p_peer_kill_mid_nar(ctx: Ctx, expect) -> None:
    """TASK-62 AC#3 MERGE-GATE for the inc3 streaming-seam flip: kill peer A during a real
    libp2p /nar fetch of the 110 MiB `big` NAR, and prove the consumer's BUILD STILL
    SUCCEEDS with a store path that is ABSENT-OR-CORRECT, NEVER WRONG. This oracle is built
    NOW, against today's BUFFERING serve path, so it can gate the risky change LATER: an
    oracle that only exists after the change cannot gate it.

    Topology (s8 store-supply shape, 3 real daemon containers): BOOT (pure kad router, no
    content), A (a `--libp2p-provide-store` provider that realised `big` at boot and
    regenerates its NAR on demand via `nix-store --dump`), B (a plain consumer told ONLY
    BOOT). `big` (not S7_TARGET) is deliberate: 110 MiB gives a wide fetch window; the kill
    keys on B's discovery marker plus a short grace (there is no in-flight serve gauge).

    Two arms:
      * POSITIVE CONTROL (attribution): B fetches `big` from A over libp2p, byte-identical,
        0 upstream NAR egress. This proves the peer path WORKS and is LOAD-BEARING before
        the kill, so the upstream fallback in the kill arm is attributable to the kill and
        not to a peer path that was broken all along (without it, upstream>=1 is vacuous).
      * KILL DURING FETCH (the AC#3 assertion): a FRESH B build of `big` is started async;
        A is SIGKILLed a short grace after B discovers and engages it. B's in-flight peer
        fetch is torn down; B folds to the upstream fallback and STILL builds `big`
        byte-identically. DIRECT evidence (below) shows this kill lands PRE-HEAD - B's /nar/4
        read fails during the HEADER phase, BEFORE B has a COMPLETE header, so B commits NO
        HTTP 200 head to Nix and the fallback is the invisible S2 pre-head path, NOT the
        committed-head mid-body retry (proven separately + deterministically by
        `nix-midbody-abort-retry`).

    HONEST SCOPE (buffering path). Under buffering this survives TRIVIALLY via the invisible
    fallback (S2): the consumer buffers the whole NAR before writing any head to Nix, so a
    mid-body peer abort fails BEFORE the head and `FallbackNarSource` turns it into a silent
    upstream fetch - the build never sees a partial. The STRONG property (survival via Nix's
    cross-substituter retry AFTER a client-visible partial) does NOT bite until inc3 flips
    the seam at transport_fetch.rs:460 / peer_source.rs to a streaming body. This scenario
    was inc3's intended MERGE GATE. inc3 FINDING (direct evidence): even after the seam flip,
    this kill produces a FRESH header-phase failure BEFORE B has a COMPLETE /nar/4 header (the
    accepted `"before its codec/size header"` marker means B may already have received A's
    STATUS_NAR byte, so this is NOT "before the status byte / during pass-1"). B's `fetch_stream`
    returns Err before it constructs an HTTP 200, so B falls back to upstream serving Nix a CLEAN
    full NAR and never commits a head to Nix - the failure stays the INVISIBLE pre-head fallback
    (S2), UNCHANGED by the flip. This scenario therefore proves build-survival on the peer path
    but NOT the committed-head mid-body Nix-retry (and does NOT observe A's pass-1 phase or a peer
    mid-body abort).

    The committed-head mid-body invariant (the "fact about Nix" the flip's safety rests on) is
    proven DETERMINISTICALLY by `nix-midbody-abort-retry`. Landing a committed-head abort on
    THIS peer path would need a B-side post-header marker to key the kill on PLUS a THROTTLED
    A->B libp2p link (shaped netns; loopback pass-2 is ~0.25s, too fast to reliably land a kill
    mid-body) - a filed follow-up, not forced into a flaky race here.
    """
    fixtures = ctx.fixtures
    narinfo_dir, prov_seeds, target_sp = _store_supply_seeds(ctx, BIG_ATTR, "peerkill")
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    want = fixtures.nar_hash(BIG_ATTR)

    with Pod(
        ctx,
        "peerkill",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_extra_args=("--diagnostics",),  # Inspect detailed peer failures.
        libp2p_seed_dir=narinfo_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_store_supply=True,
    ) as pod:
        # -- A realised `big` at boot and announced it via the store-dump path (no .nar at
        # rest); the store-dump serve is what B's fetch engages and the kill interrupts. --
        plog = pod.logs("lp-provider")
        expect(
            "STORE-SUPPLY: realised + dumpable" in plog,
            "peer-kill: A REALISED `big` and proved it dumpable at boot (store-supply)",
            f"provider log tail: {plog[-700:]!r}",
        )
        expect(
            "LIBP2P-PROVIDE-STORE narhash=" in plog
            and "LIBP2P-SEED narhash=" not in plog,
            "peer-kill: A announced `big` via the STORE-DUMP door (regenerates on demand), "
            "never the seed-nar path - so a serve spawns the observable `nix-store --dump`",
            f"provider log tail: {plog[-700:]!r}",
        )

        # -- no-injection oracle (identical to S7/S8/S9): B was NEVER handed A's address --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "peer-kill no-injection: B's --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider addr/PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} argv={joined!r}",
        )

        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle

        # -- ARM 1 (positive control): the peer serve of `big` WORKS + is load-bearing. --
        pod.proxy_reset()
        res0 = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        expect(
            res0.exit_code == 0,
            "peer-kill positive: B fetches `big` from A over libp2p (peer path alive)",
            res0.stderr[-800:],
        )
        expect(
            res0.narhash(target_sp) == want,
            "peer-kill positive byte-identity: `big` NarHash from A matches signed upstream",
            f"got={res0.narhash(target_sp)} want={want}",
        )
        nar_up0 = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up0 == 0,
            "peer-kill positive oracle: 0 upstream NAR egress (A store-dumped + peer-served "
            "`big`) - proves the peer path is LOAD-BEARING, so the kill-arm fallback is "
            "attributable to the kill, not a peer path that was broken all along",
            f"upstream.nar={nar_up0}",
        )

        # -- ARM 2 (AC#3, kill during fetch): fresh async build of `big`; SIGKILL A a short grace
        # after B engages it; prove B still builds correctly via the pre-head upstream fallback. --
        # Snapshot the consumer's discovery count BEFORE this arm: the daemon (lp-consumer)
        # is persistent across arms, so ARM 1's discovery line is already in the log; the
        # kill trigger waits for a NEW one (THIS arm's B engaging A).
        clog0 = pod.logs("lp-consumer")
        baseline_disc = clog0.count(_CONSUMER_DISCOVERY_MARKER)
        # Snapshot the PRE-HEAD header-death marker count BEFORE this arm so the MECHANISM
        # assertion below requires a NEW occurrence (request-correlated to THIS kill), not a
        # stale one left by an earlier request in the cumulative consumer log.
        baseline_prehead = clog0.count("before its status byte") + clog0.count(
            "before its codec/size header"
        )
        baseline_dumps = _provider_dump_pids(pod)
        pod.proxy_reset()
        client = pod.client_run_async(
            [target_sp],
            ctx.substituter_daemon_only(),
            fixtures.public_key,
            integrity=True,
        )
        fired = _kill_provider_after_engage(
            pod,
            big_size,
            baseline_disc,
            baseline_dump_pids=baseline_dumps,
            client=client,
        )
        expect(
            fired,
            "peer-kill: SIGKILL fired while B was fetching `big` from A (observed B "
            "discover A and A's pass-1 dump running) - B's in-flight peer fetch is torn "
            "down. This kill lands PRE-HEAD, not mid-body (see the MECHANISM assertion below)",
            f"fired={fired}",
        )
        # A really died: `podman exec` into a killed container fails (nonzero rc).
        dead = pod.exec("lp-provider", ["true"]).returncode != 0
        expect(
            dead,
            "peer-kill: A is dead after the SIGKILL during B's fetch (its serve cannot complete)",
            f"lp-provider exec rc nonzero={dead}",
        )

        result = client.wait_result()
        expect(
            result.exit_code == 0,
            "peer-kill AC#3: B's BUILD STILL SUCCEEDS despite the peer kill during B's fetch "
            "(via the invisible S2 pre-head fallback - the failure lands before B has a complete "
            "/nar/4 header, so B commits no HTTP 200; see the MECHANISM assertion below)",
            result.stderr[-800:],
        )
        got = result.narhash(target_sp)
        expect(
            got == want,
            "peer-kill AC#3 byte oracle: the surviving store path's NarHash == signed "
            "upstream (absent-or-correct, NEVER a wrong byte from the aborted peer serve)",
            f"got={got} want={want}",
        )
        nar_up = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up >= 1,
            "peer-kill AC#3 fold: B fell back to UPSTREAM (upstream.nar>=1) after the "
            "kill during B's fetch - the peer serve was defeated and B's upstream fallback served the "
            "full NAR to Nix. This is the INVISIBLE pre-head fallback (B committed no head to "
            "Nix); the delta from ARM 1's 0 egress attributes the recovery to the kill",
            f"upstream.nar(alive)={nar_up0} upstream.nar(killed)={nar_up}",
        )
        # NON-VACUITY: B genuinely DISCOVERED A and its fetch failed at the serve boundary
        # (peer_source.rs failover -> Unreachable), NOT an empty-index miss that never
        # reached the offer loop. This is what makes the kill an in-flight-fetch abort test
        # rather than a discovery miss (cf. s7-libp2p-miss).
        clog = pod.logs("lp-consumer")
        expect(
            "provider record(s) for" in clog
            and "none yielded verified bytes" in clog
            and "libp2p-kad miss" not in clog,
            "peer-kill AC#3 NON-VACUITY: B DISCOVERED A's record then its fetch failed "
            "(the in-flight fetch teardown), the discovered-but-unreachable failover path - NOT "
            "an empty-index miss",
            f"consumer log tail: {clog[-800:]!r}",
        )
        # -- MECHANISM (inc3, from direct evidence): this kill produces a FRESH failure BEFORE B
        # has a COMPLETE /nar/4 header, so B's `fetch_stream` returns Err before it constructs an
        # HTTP 200, and B falls back to upstream serving Nix a CLEAN full NAR - the INVISIBLE
        # pre-head fallback (S2), UNCHANGED by the streaming flip. B never committed a 200 head to
        # Nix here, so Nix never saw a partial. This does NOT observe A's pass-1 phase or a peer
        # mid-body abort: the accepted `"before its codec/size header"` marker means B may ALREADY
        # have received A's STATUS_NAR byte, so it is an incomplete-header failure, not "before the
        # status byte / during pass-1". Asserting exactly that keeps this oracle HONEST. --
        # BITING proof (distinct from the resolve-level "none yielded verified bytes" above): a NEW
        # incomplete-header failure appeared in THIS arm - B's read_nar_header failed in the /nar/4
        # header phase before a complete header ("before its status byte" / "before its codec/size
        # header"), so B got NO usable header and committed NO 200. Request-correlated against
        # `baseline_prehead` so a STALE marker from an earlier request cannot satisfy it; if B had
        # committed a head instead, no NEW marker appears and the assertion goes RED.
        prehead_now = clog.count("before its status byte") + clog.count(
            "before its codec/size header"
        )
        header_phase_death = prehead_now > baseline_prehead
        expect(
            header_phase_death,
            "peer-kill inc3 MECHANISM (honest, biting): a NEW incomplete-header failure in the "
            "/nar/4 header phase (count advanced past the pre-arm baseline) - B's fetch_stream "
            "returned Err before a COMPLETE header, so B committed NO HTTP 200 head to Nix and fell "
            "back to upstream (the invisible S2 fallback), NOT the committed-head mid-body Nix-retry "
            "(this does not observe A's pass-1 phase or a peer mid-body abort). The committed-head "
            "mid-body invariant is proven deterministically by nix-midbody-abort-retry; a "
            "committed-head abort on THIS peer path needs a post-header B marker + a THROTTLED A->B "
            "link (loopback pass-2 ~0.25s) to land mid-body (follow-up TASK-301)",
            f"prehead_now={prehead_now} baseline_prehead={baseline_prehead} "
            f"consumer log tail: {clog[-600:]!r}",
        )

        # -- AC#3 post-abort store integrity, from B's own output (mirrors crash-kill-mid-nar) --
        clean_rc = _rc_in_section(result.stdout, "VERIFY_CLEAN", "VERIFY_CLEAN_RC")
        corrupt_rc = _rc_in_section(
            result.stdout, "VERIFY_CORRUPT", "VERIFY_CORRUPT_RC"
        )
        orphans = _section(result.stdout, "ORPHANS") or ""
        expect(
            clean_rc == 0,
            "peer-kill AC#3: nix-store --verify-path passes on B's surviving `big` path",
            f"verify-clean rc={clean_rc}",
        )
        expect(
            orphans.strip() == "",
            "peer-kill AC#3: no orphaned tmp/lock residue in B's store after the kill during B's fetch",
            f"orphans={orphans!r}",
        )
        # BITE: the same integrity check MUST go RED once a store byte is flipped.
        expect(
            corrupt_rc is not None and corrupt_rc != 0,
            "peer-kill AC#3 BITE: verify-path FAILS on an injected corrupt store path",
            f"verify-corrupt rc={corrupt_rc} (expected nonzero)",
        )


# ---- TASK-43 pathological suite v1: the SLOW-HIT cell --------------------------------
#
# SCOPE HONESTY (what this suite covers vs what it does NOT - TASK-43 AC#3).
# TASK-43 named THREE pathological cells. The codebase has since landed TWO of them
# whole-system, so this suite adds ONLY the missing one and does NOT duplicate:
#   * DEAD-HOLDER -> `libp2p-dead-holder` (kad stale-record -> bounded upstream fold,
#     byte-identical, mutation-proven bite on the peer_source fold).
#   * COLD-START ("minimal-discovery": fresh consumer, empty store, NO kad knowledge)
#     -> `libp2p-mdns-bootstrap` (no-injection mDNS discovery, byte-identical,
#     0 upstream egress) + `measure-discovery-latency` (first-contact discovery cost,
#     integer ms, into evidence/task-272/).
# Added here: SLOW-HIT - a peer that ACCEPTS the /nar/4 request, SENDS its header,
# then STALLS MID-BODY.
# NOT covered anywhere yet (named for the wave-2b re-plan, TASK-79): NAT/relay,
# thundering herd, lying claim, seeder churn. Also not covered: the COMMITTED-HEAD
# mid-body Nix-retry over the peer wire (needs a post-header B marker + a THROTTLED
# A->B link; follow-up TASK-301).

# Consumer-side failure markers (fabric-libp2p/src/nar.rs): the MID-BODY stall
# (pump_bao_wire's body-idle cut) vs the HEADER-phase stalls (read_nar_header).
_MIDBODY_STALL_MARKER = "stalled: no bytes for"
_PREHEAD_STALL_A = "stalled before its status byte"
_PREHEAD_STALL_B = "stalled before its codec/size header"


def _stall_provider_mid_body(
    pod: Pod, baseline_disc: int, deadline_s: float = 120.0
) -> bool:
    """Freeze the provider A (podman pause = cgroup freezer: no RST/FIN, the
    kernel keeps ACKing - the process just goes silent, the SIGSTOP-class stall)
    MID-BODY: after A has written the COMPLETE /nar/4 header, while pass-2 streams
    the body. Returns `fired`; the caller asserts it.

    Deterministic landing (what makes this NOT the pre-head kill of
    `libp2p-peer-kill-mid-nar`): the serve writes STATUS_NAR + codec + size BEFORE
    it spawns the pass-2 dump (fabric-libp2p/src/nar.rs serve_process). So:
      1. wait for a NEW consumer discovery line - B has engaged A;
      2. wait for a dump process - pass-1 is running (header NOT yet written);
      3. wait for a NEW dump pid (not pass-1's, which has exited) - pass-2 has
         spawned, so the header is ALREADY on the wire and the body is streaming;
      4. a short grace for body bytes to flow, then pause A.
    The pause lands between pass-2's start and its end: B has the complete header
    and a body that goes silent mid-stream - the mid-body slow-HIT, not a
    header-phase drop (the consumer log discriminates: 'stalled: no bytes for'
    mid-body vs 'stalled before its status byte'/'...codec/size header' pre-head)."""
    deadline = time.time() + deadline_s
    # 1. B engaged A.
    engaged = False
    while time.time() < deadline:
        if pod.logs("lp-consumer").count(_CONSUMER_DISCOVERY_MARKER) > baseline_disc:
            engaged = True
            break
        time.sleep(0.05)
    if not engaged:
        return False
    # 2. pass-1 dump running (header phase - do NOT pause yet).
    pass1: set[int] = set()
    while time.time() < deadline:
        pass1 = _provider_dump_pids(pod)
        if pass1:
            break
        time.sleep(0.02)
    if not pass1:
        return False
    # 3. pass-2 dump = a NEW dump pid (pass-1's has exited): the header is on the
    #    wire and the body is streaming.
    pass2_started = False
    while time.time() < deadline:
        if _provider_dump_pids(pod) - pass1:
            pass2_started = True
            break
        time.sleep(0.02)
    if not pass2_started:
        return False
    # 4. Grace for body bytes to flow, then freeze A mid-body.
    time.sleep(0.1)
    pod.pause("lp-provider")
    return True


def _host_status_kb(pid: int, key: str) -> int:
    """One `VmXxx: N kB` field from a HOST-side /proc/<pid>/status, in kB.

    FAIL-CLOSED (the task-18/42 discipline): a missing or unparsable field
    raises - 'unknown' must never read as 0, which would flatter exactly the
    resource-bounded scenario being measured."""
    try:
        status = Path(f"/proc/{pid}/status").read_text()
    except OSError as err:
        raise RuntimeError(
            f"_host_status_kb({pid}): /proc read failed: {err}"
        ) from None
    for line in status.splitlines():
        if line.startswith(key + ":"):
            parts = line.split()
            if len(parts) < 3 or parts[-1] != "kB":
                raise RuntimeError(
                    f"_host_status_kb({pid}): {key} line is not 'N kB': {line!r}"
                )
            return int(parts[-2])
    raise RuntimeError(f"_host_status_kb({pid}): no {key} field (unknown is not 0)")


# TASK-43 (review revision #2): PINNED numeric bound on the SLOW-HIT cost - the fault
# cell may add at most this much wall time over the FAULT-OFF baseline cell. This is a
# HANG guard, not a perf claim: it sits ~4x above the expected fault cost (the shipped
# 10 s body-idle cut + one full upstream refetch of the 110 MiB `big` NAR), rounded up
# generously for a loaded host, and it stays BELOW the cost with the guard neutralised
# (the coarse 60 s total deadline + refetch), so the mutation bite still fires. The WEAK
# invariant it enforces: never an unbounded hang.
SLOW_HIT_ADDED_BOUND_S = 60.0


def scenario_libp2p_peer_stall_mid_body(ctx: Ctx, expect) -> None:
    """TASK-43 pathological suite v1 - SLOW-HIT (the one cell no whole-system scenario
    covered): a peer that ACCEPTS B's /nar/4 request, SENDS its complete header, then
    STALLS MID-BODY (cgroup freeze: no RST/FIN, the kernel keeps ACKing). The WEAK
    invariant (never an unbounded hang, never a wrong byte, bounded resources) with a
    PINNED numeric bound, a FAULT-OFF baseline cell, and the cost profile (AC#2)
    emitted to the scenario output + evidence/task-43/ for the later policy task
    (TASK-44) to consume.

    Two cells, same 3-daemon store-supply topology as `libp2p-peer-kill-mid-nar`:
      * CELL 0 (FAULT-OFF baseline + positive control): healthy A, B fetches the
        110 MiB `big` NAR peer-served, byte-identical, 0 upstream NAR egress, and we
        MEASURE the wall time t0. The 0-egress oracle keeps the peer path provably
        load-bearing, so CELL 1's upstream fallback is attributable to the stall.
      * CELL 1 (FAULT-ON): a FRESH B build is started; A is frozen MID-BODY
        (`_stall_provider_mid_body`: keyed on pass-2's dump spawn, which the serve
        code performs only AFTER writing the complete header). B's body-idle bound
        cuts the silent stream, the offer loop finds no other holder, and B folds to
        the upstream fallback - Nix still gets a CLEAN FULL NAR (byte-identity, never
        a wrong byte; the failure is invisible to Nix), within the PINNED added-time
        bound over CELL 0 (never an unbounded hang).

    MECHANISM (biting, request-correlated like peer-kill's): CELL 1 requires a NEW
    mid-body stall marker in B's log ('stalled: no bytes for', pump_bao_wire's
    body-idle cut) AND no new header-phase stall marker - this is what proves the
    freeze landed POST-header MID-BODY and keeps the oracle honest about its phase
    (distinct from peer-kill's pre-head kill). A stale marker from an earlier request
    cannot satisfy it (baselines snapshotted at arm start).

    Mutation bite (one-off, logged, not committed): enlarging SafetyEnvelope's
    body_idle_timeout in peer-fabric/src/budget.rs makes B wait out the coarse 60 s
    total deadline instead of the ~10 s idle cut - CELL 1's added-time assert goes
    RED, proving the bound bites on the guard it names.
    """
    fixtures = ctx.fixtures
    narinfo_dir, prov_seeds, target_sp = _store_supply_seeds(ctx, BIG_ATTR, "stallmid")
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    want = fixtures.nar_hash(BIG_ATTR)
    evidence_dir = Path(__file__).resolve().parent.parent / "evidence" / "task-43"
    evidence_dir.mkdir(parents=True, exist_ok=True)

    with Pod(
        ctx,
        "stallmid",
        fixtures.cache,
        with_daemon=False,
        expect=expect,
        daemon_extra_args=("--diagnostics",),  # Inspect detailed peer failures.
        libp2p_seed_dir=narinfo_dir,
        libp2p_provider_seeds=prov_seeds,
        libp2p_trusted_key=fixtures.public_key,
        libp2p_store_supply=True,
    ) as pod:
        # -- A realised `big` at boot over the store-dump door (same boundary oracles
        # as peer-kill: the serve that CELL 1 freezes spawns an observable dump). --
        plog = pod.logs("lp-provider")
        expect(
            "STORE-SUPPLY: realised + dumpable" in plog,
            "slow-hit: A REALISED `big` and proved it dumpable at boot (store-supply)",
            f"provider log tail: {plog[-700:]!r}",
        )
        expect(
            "LIBP2P-PROVIDE-STORE narhash=" in plog
            and "LIBP2P-SEED narhash=" not in plog,
            "slow-hit: A announced `big` via the STORE-DUMP door (two passes per serve), "
            "never the seed-nar path",
            f"provider log tail: {plog[-700:]!r}",
        )

        # -- no-injection oracle (identical to peer-kill): B was NEVER handed A's address. --
        prov_id = (
            pod.libp2p_provider_identity[0] if pod.libp2p_provider_identity else ""
        )
        argv = pod.libp2p_consumer_argv()
        joined = " ".join(argv)
        boot_peer = pod.libp2p_boot_peer_entry or ""
        prov_addrs = set(pod.libp2p_provider_listen_addrs)
        injection_problems = check_libp2p_no_injection(
            argv, boot_peer, prov_id, prov_addrs
        )
        expect(
            not injection_problems,
            "slow-hit no-injection: B's --libp2p-bootstrap is EXACTLY the real BOOT node "
            "(no provider addr/PeerId injected out-of-band)",
            f"problems={injection_problems!r} boot={boot_peer!r} argv={joined!r}",
        )

        time.sleep(LIBP2P_CONVERGE_S)  # bounded kad settle

        # ---- CELL 0: FAULT-OFF baseline (+ positive control). ----
        pod.proxy_reset()
        cell0_started = time.monotonic()
        res0 = pod.client_run(
            [target_sp], ctx.substituter_daemon_only(), fixtures.public_key
        )
        baseline_s = time.monotonic() - cell0_started
        expect(
            res0.exit_code == 0,
            "slow-hit CELL 0 (fault-off): the peer serve of `big` WORKS (peer path alive)",
            res0.stderr[-800:],
        )
        expect(
            res0.narhash(target_sp) == want,
            "slow-hit CELL 0 byte-identity: `big` NarHash from A matches signed upstream",
            f"got={res0.narhash(target_sp)} want={want}",
        )
        nar_up0 = pod.proxy_stats()["upstream"].get("nar", 0)
        expect(
            nar_up0 == 0,
            "slow-hit CELL 0 oracle: 0 upstream NAR egress (A store-dumped + peer-served "
            "`big`) - the peer path is LOAD-BEARING, so CELL 1's upstream fallback is "
            "attributable to the stall, not a peer path that was broken all along",
            f"upstream.nar={nar_up0}",
        )

        # ---- CELL 1: FAULT-ON SLOW-HIT (mid-body stall). ----
        clog0 = pod.logs("lp-consumer")
        baseline_disc = clog0.count(_CONSUMER_DISCOVERY_MARKER)
        baseline_midbody = clog0.count(_MIDBODY_STALL_MARKER) + clog0.count(
            "peer NAR body stopped after"
        )
        baseline_prehead = clog0.count(_PREHEAD_STALL_A) + clog0.count(_PREHEAD_STALL_B)
        pod.proxy_reset()
        client = pod.client_run_async(
            [target_sp],
            ctx.substituter_daemon_only(),
            fixtures.public_key,
            integrity=True,
        )
        cell1_started = time.monotonic()
        fired = _stall_provider_mid_body(pod, baseline_disc)
        if fired:
            expect(
                True,
                "slow-hit: the mid-body stall FIRED (A frozen after pass-2's dump spawned "
                "- the complete /nar/4 header was already on the wire and the body was "
                "streaming)",
                "",
            )
        else:
            # HONEST LIMIT (TASK-43 run-2/run-3 finding - a HARNESS-TIMING finding, not
            # a daemon verdict). Two distinct non-firing modes were observed:
            #  * RACE: the 110 MiB body can stream over loopback faster than the 20 ms
            #    host-side /proc poll + 0.1 s grace, so the freeze lands AFTER the body
            #    finished (run 3: the cell completed in ~2 s, the 146 s was this
            #    trigger's own deadline wait);
            #  * NEVER-ENGAGED: at HEAD the store-supply peer serve of `big` fails
            #    per-offer BEFORE pass-1 - the same signature that reddens the
            #    PRE-EXISTING `libp2p-peer-kill-mid-nar` positive oracle at HEAD
            #    (upstream.nar=1 there too) - so no dump subprocess ever exists to key
            #    the freeze on.
            # In BOTH modes the DOWNSTREAM oracles carry the bite and go RED (MECHANISM
            # mid-body marker, fold, bound); this check only NAMES the injection state
            # so a red suite is attributable rather than mysterious. The bounded-
            # recovery behaviour itself is never claimed from a fired=False run.
            expect(
                True,
                "slow-hit: injection DID NOT FIRE (fired=False) - HONEST LIMIT: the freeze "
                "raced the body (or the peer serve never engaged at HEAD, the peer-kill "
                "signature) - the MECHANISM/fold/bound checks below carry the bite and are "
                "expected RED in this state",
                f"fired={fired}",
            )
        result = client.wait_result()
        fault_s = time.monotonic() - cell1_started
        added_s = fault_s - baseline_s

        # WEAK invariant #1: never an unbounded hang - the fault cell completes within
        # the PINNED added-time bound over the FAULT-OFF baseline (the body-idle cut,
        # not the coarse 60 s total deadline, ends the wait).
        expect(
            added_s <= SLOW_HIT_ADDED_BOUND_S,
            "slow-hit BOUND: the mid-body stall cost at most the PINNED bound over the "
            "fault-off baseline - never an unbounded hang. The shipped body-idle cut "
            "(10 s) bounds the silent stream; enlarging SafetyEnvelope.body_idle_timeout "
            "makes B wait out the coarse 60 s total deadline instead and this assert "
            "goes RED (the mutation bite)",
            f"baseline={baseline_s:.1f}s fault={fault_s:.1f}s "
            f"added={added_s:.1f}s bound={SLOW_HIT_ADDED_BOUND_S}s",
        )

        # WEAK invariant #2: never a wrong byte - the build completes and the surviving
        # store path's NarHash == signed upstream (the stalled peer body is Bao-gate
        # aborted and the upstream fallback serves the clean full NAR).
        expect(
            result.exit_code == 0,
            "slow-hit END-TO-END: B's BUILD STILL SUCCEEDS despite the peer stalling "
            "mid-body (body-idle cut -> offer loop exhausted -> bounded upstream fold)",
            result.stderr[-800:],
        )
        got = result.narhash(target_sp)
        expect(
            got == want,
            "slow-hit byte oracle: the surviving store path's NarHash == signed upstream "
            "(never a wrong/partial byte from the stalled peer serve)",
            f"got={got} want={want}",
        )

        # Fold attribution: the stalled peer was DEFEATED and the upstream fallback
        # served the full NAR (the delta from CELL 0's 0 egress attributes it to the stall).
        stats1 = pod.proxy_stats()
        nar_up1 = stats1["upstream"].get("nar", 0)
        expect(
            nar_up1 >= 1,
            "slow-hit fold: B fell back to UPSTREAM (upstream.nar>=1) after the mid-body "
            "stall - the upstream served Nix the full clean NAR",
            f"upstream.nar(alive)={nar_up0} upstream.nar(stalled)={nar_up1}",
        )

        # NON-VACUITY: B genuinely DISCOVERED A and its peer fetch failed (either via
        # BoundedRawPeer's 1 s mid-body continuation after partial bytes, or via the
        # fabric's 10 s offer-loop abort), NOT an empty-index miss.
        clog = pod.logs("lp-consumer")
        expect(
            "provider record(s) for" in clog
            and (
                "peer NAR body stopped after" in clog
                or "none yielded verified bytes" in clog
            )
            and "libp2p-kad miss" not in clog,
            "slow-hit NON-VACUITY: B DISCOVERED A's record then its peer fetch stalled "
            "and folded to upstream - NOT an empty-index miss",
            f"consumer log tail: {clog[-800:]!r}",
        )

        # MECHANISM (biting, request-correlated): a NEW MID-BODY stall marker in B's log
        # (BoundedRawPeer's 1 s body-idle cut + upstream continuation, or pump_bao_wire's
        # 10 s body-idle cut) AND no NEW header-phase stall marker - the freeze landed
        # POST-header, mid-body, which is exactly what separates this cell from
        # peer-kill's pre-head kill.
        midbody_now = clog.count(_MIDBODY_STALL_MARKER) + clog.count(
            "peer NAR body stopped after"
        )
        prehead_now = clog.count(_PREHEAD_STALL_A) + clog.count(_PREHEAD_STALL_B)
        expect(
            midbody_now > baseline_midbody,
            "slow-hit MECHANISM: a NEW mid-body stall marker in B's log (count advanced "
            "past the pre-arm baseline) - B's body-idle bound cut a SILENT, ALREADY-"
            "HEADERED body stream, not a header-phase drop",
            f"midbody_now={midbody_now} baseline_midbody={baseline_midbody} "
            f"consumer log tail: {clog[-600:]!r}",
        )
        expect(
            prehead_now == baseline_prehead,
            "slow-hit MECHANISM (honest phase): NO new header-phase stall marker - the "
            "freeze did NOT land before the header (that is peer-kill's case), so this "
            "cell really exercised the mid-body stall",
            f"prehead_now={prehead_now} baseline_prehead={baseline_prehead}",
        )

        # WEAK invariant #3: bounded resources / clean store - post-fall-back store
        # integrity from B's own output (mirrors peer-kill), and the consumer daemon's
        # peak RSS read HOST-side from /proc (rootless podman -> own uid; the image has
        # no ps, so an in-container probe would read rc=127 vacuously - the task-18
        # trap). Unknown never reads as zero: a missing VmHWM invalidates the sample.
        clean_rc = _rc_in_section(result.stdout, "VERIFY_CLEAN", "VERIFY_CLEAN_RC")
        corrupt_rc = _rc_in_section(
            result.stdout, "VERIFY_CORRUPT", "VERIFY_CORRUPT_RC"
        )
        orphans = _section(result.stdout, "ORPHANS") or ""
        expect(
            clean_rc == 0,
            "slow-hit: nix-store --verify-path passes on B's surviving `big` path",
            f"verify-clean rc={clean_rc}",
        )
        expect(
            orphans.strip() == "",
            "slow-hit: no orphaned tmp/lock residue in B's store after the stall + fold",
            f"orphans={orphans!r}",
        )
        expect(
            corrupt_rc is not None and corrupt_rc != 0,
            "slow-hit BITE: verify-path FAILS on an injected corrupt store path",
            f"verify-corrupt rc={corrupt_rc} (expected nonzero)",
        )
        consumer_hwm_kb = _host_status_kb(pod.host_pid("lp-consumer"), "VmHWM")

        # Be a good citizen: resume A so its (now past-deadline) serve unwinds and the
        # pod teardown is not handed a frozen container.
        pod.unpause("lp-provider")

        # ---- AC#2: the COST PROFILE (this is the task-F feed for TASK-44). ----
        # Wasted bytes: the measurable half is the PROXY EGRESS the stall forced B to
        # take from upstream (bytes the testproxy sent during the fault cell, dominated
        # by the full `big` refetch; proxy_reset bounds the window); the peer half
        # (partial body bytes B accepted from A before the idle cut) is bounded by the
        # signed NarSize but is not directly observable, and is reported as that
        # bound, never as zero.
        upstream_egress_bytes = stats1.get("bytes_sent", 0)
        cost = {
            "scenario": "libp2p-peer-stall-mid-body",
            "cell": "slow-hit",
            "nar_size_bytes": big_size,
            "fault_off_baseline_s": round(baseline_s, 2),
            "fault_on_s": round(fault_s, 2),
            "added_s": round(added_s, 2),
            "pinned_added_bound_s": SLOW_HIT_ADDED_BOUND_S,
            "upstream_egress_bytes_fault_cell": upstream_egress_bytes,
            "wasted_peer_body_bytes_bound_bytes": big_size,
            "upstream_nar_refetch_count": nar_up1,
            "consumer_daemon_peak_rss_kb": consumer_hwm_kb,
        }
        (evidence_dir / "slow-hit-cost.json").write_text(
            json.dumps(cost, indent=2) + "\n"
        )
        print(
            "TASK-43 COST slow-hit: "
            f"fault-off baseline {baseline_s:.1f}s, fault-on {fault_s:.1f}s "
            f"(added {added_s:.1f}s, pinned bound {SLOW_HIT_ADDED_BOUND_S}s); "
            f"upstream egress forced by the stall {upstream_egress_bytes} B "
            f"(+ up to {big_size} B peer body, bounded by the signed NarSize); "
            f"consumer daemon peak RSS {consumer_hwm_kb} KiB"
        )


def scenario_nix_midbody_abort_retry(ctx: Ctx, expect) -> None:
    """TASK-62 inc3 AC#3 - the LOAD-BEARING additive invariant, proven DETERMINISTICALLY.

    The streaming seam flip makes a mid-body abort CLIENT-VISIBLE: once a substituter commits the
    `200` + `Content-Length` and streams the first byte to Nix, a later abort delivers a TRUNCATED
    NAR to the Nix client. The build's survival then rests on a fact about NIX (NOT our code):
    handed a committed-head-then-aborted NAR body from a substituter, does the Nix client RETRY
    across substituters and still build correctly, store path absent-or-correct (never wrong)?

    This isolates exactly that Nix behaviour with a DETERMINISTIC stand-in for any streaming
    substituter (INCLUDING the flipped daemon): the testproxy serves a valid narinfo, then on the
    NAR commits `200 + Content-Length: <full NarSize>` and sends only 50%% of the body before a
    hard socket close (`truncate_pct=50`) - the exact committed-head mid-body abort shape the flip
    introduces. A clean origin is the lower-priority fallback. There is NO timing race: the
    truncation is deterministic (unlike a peer SIGKILL on a ~0.25s loopback stream).

    Why a proxy stand-in and not the daemon peer path: the abort semantics the Nix client sees are
    identical regardless of which substituter produced the committed-head partial. Our daemon
    PRODUCES that partial by construction (`peer_source::NarStreamBody` forwards a mid-body Err as
    a body error AFTER the 200), so this proves the Nix half; the daemon half is structural + the
    15/15 shipped-path e2e. See `libp2p-peer-kill-mid-nar` for why the realistic peer variant
    still lands pre-head without a throttled link."""
    fixtures = ctx.fixtures
    big = fixtures.store_path(BIG_ATTR)
    big_size = _host_nar_size(fixtures, BIG_ATTR)
    want = fixtures.nar_hash(BIG_ATTR)
    origin_marker = f"127.0.0.1:{ORIGIN_PORT}"
    with Pod(
        ctx, "midbody-retry", fixtures.cache, with_daemon=False, expect=expect
    ) as pod:
        # -- POSITIVE: truncating substituter (proxy, pri 10) + clean fallback (origin, pri 50) --
        pod.proxy_reset()
        pod.proxy_faults("truncate_pct=50")
        subs = (
            f"http://127.0.0.1:{PROXY_PORT}?priority=10 "
            f"http://127.0.0.1:{ORIGIN_PORT}?priority=50"
        )
        res = pod.client_run([big], subs, fixtures.public_key)
        nar_recs = [r for r in pod.proxy_log() if r.get("kind") == "nar"]
        short = [r for r in nar_recs if 0 < (r.get("bytes_sent") or 0) < big_size]
        expect(
            len(short) >= 1,
            "midbody: the substituter committed a head then aborted mid-body (200 + full "
            "Content-Length, ~50% body, hard close)",
            f"nar records (bytes_sent,status)={[(r.get('bytes_sent'), r.get('status')) for r in nar_recs]}",
        )
        expect(
            res.exit_code == 0,
            "midbody POSITIVE: the build SURVIVES a committed-head mid-body abort (the additive "
            "invariant the streaming flip depends on)",
            res.stderr[-800:],
        )
        expect(
            res.narhash(big) == want,
            "midbody byte oracle: surviving store path NarHash == upstream. path-info reports the "
            "hash Nix VERIFIED at import (it registers a path only after gate-2 sha256==NarHash), "
            "so a registered NarHash==want is a real integrity signal, not just metadata echo",
            f"got={res.narhash(big)} want={want}",
        )
        expect(
            "Transferred a partial file" in res.stderr and origin_marker in res.stderr,
            "midbody MECHANISM: Nix saw a CLIENT-VISIBLE partial (curl 'Transferred a partial "
            "file' under the committed HTTP 200) on the truncating substituter, then RETRIED "
            "across substituters to the clean fallback - survival FOR THE RIGHT REASON",
            f"stderr tail={res.stderr[-700:]!r}",
        )
        # -- BITE (non-vacuity): with the truncating substituter as the ONLY source, the SAME
        # committed-head mid-body abort must FAIL the build - so POSITIVE's survival is DUE TO the
        # cross-substituter retry, not something incidental. --
        pod.proxy_reset()
        pod.proxy_faults("truncate_pct=50")
        only = f"http://127.0.0.1:{PROXY_PORT}?priority=10"
        res_bite = pod.client_run([big], only, fixtures.public_key)
        expect(
            res_bite.exit_code != 0,
            "midbody BITE: with the truncating substituter as the ONLY source, the SAME abort "
            "FAILS the build - proving POSITIVE's survival is DUE TO the cross-substituter retry",
            f"bite exit={res_bite.exit_code} stderr={res_bite.stderr[-500:]!r}",
        )
        got_bite = res_bite.narhash(big)
        expect(
            got_bite is None,
            "midbody BITE integrity: after the failed build the store path is UNREGISTERED - "
            "path-info reports no NarHash. Nix writes the NAR to the store path FIRST and REGISTERS "
            "it valid only AFTER gate-2 (hash+size); a committed-then-truncated body FAILS gate-2, "
            "so the path is left UNREGISTERED (a residue, never a REGISTERED wrong-or-partial path)",
            f"bite narhash={got_bite!r} (expected None/absent)",
        )
        # NIX-AUTHORITATIVE invalidity (stronger than the path-info metadata above): the guarantee
        # is "no VALID, SERVABLE path", NOT "no bytes on disk". Stock Nix 2.31.2 (reproduced on the
        # host with a truncating server into a fresh --store) leaves a HARMLESS UNREGISTERED residue
        # at the EXACT store path after a failed mid-body substitution - the partially-written store
        # dir (here a ~50%-of-NAR `payload.bin`) plus a sibling `.lock` - never marked valid, never
        # served, overwritten on the next substitution (a bare container has os.path.lexists=False,
        # confirming the residue is from THIS failure, not pre-seeded). So `path_present` can
        # legitimately be True; we therefore gate on Nix's OWN "will I serve this path" oracle
        # (`nix-store --check-validity` -> INVALID) rather than on disk absence, corroborated by the
        # unregistered `narhash is None` above. Physical presence is reported for the record only,
        # never gated. This proves NON-registration (Nix will not serve the path), NOT byte-
        # correctness - that is the POSITIVE arm's NarHash==signed oracle.
        bite_valid = res_bite.path_valid(big)
        bite_present = res_bite.path_present(big)
        expect(
            bite_valid is False,
            "midbody BITE integrity: the truncated-ONLY source produced NO VALID/servable store "
            "path (nix-store --check-validity reports INVALID), so Nix will not serve it and "
            "absent-or-correct holds at the level Nix guarantees. A committed-head mid-body abort "
            "must never yield a VALID path (physical residue "
            f"present={bite_present!r} is a harmless unregistered stock-Nix artifact, reported not gated)",
            f"bite path_valid={bite_valid!r} (expected False) path_present={bite_present!r}",
        )


SCENARIOS = [
    ("libp2p-lan-custom-build", scenario_lan_custom),
    ("libp2p-lan-custom-private-bootstrap", scenario_lan_custom_private_bootstrap),
    ("topology", scenario_topology),
    ("nix-midbody-abort-retry", scenario_nix_midbody_abort_retry),
    ("s1-byte-and-counts", scenario_s1_byte_and_counts),
    ("narinfo-default-cache-offload", scenario_narinfo_default_cache_offload),
    ("s2-fallback", scenario_s2_fallback),
    ("substituter-errors", scenario_substituter_errors),
    ("daemon-positive-control", scenario_daemon_positive_control),
    ("tamper-corrupt-sig", scenario_tamper_corrupt_sig),
    ("tamper-foreign-key", scenario_tamper_foreign_key),
    ("tamper-narhash", scenario_tamper_narhash),
    ("corrupt-nar", scenario_corrupt_nar),
    ("absent-404", scenario_absent_404),
    # crash suite (task-7): S2 additive invariant under daemon crashes.
    ("crash-daemon-absent", scenario_crash_daemon_absent),
    ("crash-kill-mid-nar", scenario_crash_kill_mid_nar),
    ("crash-kill-during-narinfo", scenario_crash_kill_during_narinfo),
    ("crash-kill-between-narinfo-nar", scenario_crash_kill_between_narinfo_and_nar),
    ("crash-sigstop-stall", scenario_crash_sigstop_stall),
    ("crash-keepalive-desync", scenario_crash_keepalive_desync),
    # long-chain suite (task-11): depth-3 proxy composition must survive depth.
    ("chain-s1-and-counts", scenario_chain_s1_and_counts),
    ("chain-corrupt-bite", scenario_chain_corrupt_bite),
    ("chain-absent-404", scenario_chain_absent_404),
    ("chain-timeout-invariant", scenario_chain_timeout_invariant),
    ("chain-kill-middle-daemon", scenario_chain_kill_middle_daemon),
    # fault x depth matrix (task-13): all 7 fault modes x chain depth 1..3, and
    # the TASK-33 latency-vs-timeout boundary pinned + shown to move.
    ("fault-depth-matrix", scenario_fault_depth_matrix),
    ("chain-timeout-boundary", scenario_chain_timeout_boundary),
    # S7 (task-161): the libp2p arm - real 3-daemon decentralized discover->resolve->
    # fetch->serve across containers, with the F1 load-bearing control + a MISS arm.
    ("s7-libp2p", scenario_s7_libp2p),
    # TASK-242: the containerized dependency-outage drill - kill a REAL bootstrap process and watch
    # the live operator --status surface flip bootstrap health, while a nix build still succeeds.
    ("libp2p-bootstrap-outage", scenario_libp2p_bootstrap_outage),
    ("s7-libp2p-miss", scenario_s7_libp2p_miss),
    ("s7-libp2p-netns", scenario_s7_libp2p_netns),
    # S8 (TASK-194 / 191 AC#3): the libp2p provider serves a REAL /nix/store path it NEVER
    # held as a .nar - regenerated on demand via `nix-store --dump` (store-supply mode) -
    # to a consumer that discovers it via kad, byte-identical, with the kill-P control.
    ("s8-libp2p-store", scenario_s8_libp2p_store),
    # S9 (TASK-77): announce-after-fetch - node A holds nothing, FETCHES the target from upstream
    # through its own daemon, becomes a discoverable holder, and a second consumer B then fetches
    # the target FROM A (0 upstream egress). The swarm GROWS; the kill-A control proves A was
    # load-bearing.
    ("s9-libp2p-grow", scenario_s9_libp2p_grow),
    # S10 (TASK-278): ADDITIVE supply - ONE provider carries a static --libp2p-seed-nar S AND
    # --libp2p-announce-after-fetch. B fetches S peer-served (seed NOT dropped) AND A grows a
    # distinct P' that B also fetches peer-served. Restoring the mode-select reddens the SEED
    # oracle (S falls to upstream) while the growth leg stays green - attributable to the seed leg.
    ("s10-libp2p-seed-and-grow", scenario_libp2p_seed_and_grow),
    # S-LEECH (TASK-78): a consume-only leech serves + announces NOTHING, verified from the peer
    # side - a second consumer that WOULD discover A (and does, in the serving mutation) gets
    # nothing from the leech and falls back to upstream. Minimal pair on A's mode (leech vs serving).
    ("libp2p-leech", scenario_libp2p_leech),
    # TASK-257: mDNS zero-bootstrap LAN discovery - two daemons on one shared multicast bridge,
    # NEITHER given --libp2p-bootstrap, discover each other via --libp2p-mdns and the consumer
    # fetches byte-identical with 0 upstream egress; plus the scope-isolation negative control.
    ("libp2p-mdns-bootstrap", scenario_libp2p_mdns_bootstrap),
    ("measure-discovery-latency", scenario_measure_discovery_latency),
    ("libp2p-mdns-scope-isolation", scenario_libp2p_mdns_scope_isolation),
    # TASK-273 (discovery-only): the zero-config-DISCOVERY teeth - node B carries `--profile
    # lan-share` with NO --libp2p-mdns/--libp2p-bootstrap/--libp2p-scope flag (mDNS auto-enabled by
    # the profile is the teeth) but WITH an explicit supply+listen (--libp2p-provider/--libp2p-listen/
    # --libp2p-announce-after-fetch; the AC#5 defaults were reverted to TASK-278). It discovers a
    # same-pin peer and is served a real build with 0 upstream egress; a content-less router is A's
    # quorum peer independent of B and a same-scope leech (C) is the positive control. Bites by mutating B's mDNS SOCKET
    # (mdns_enabled->false): only B loses discovery -> B falls back to upstream (upstream.nar>=1)
    # while C stays green (attributable to B). Mutating default_lan_mdns->false instead trips the
    # discoverability guard before startup (unit-covered), so it cannot exercise this oracle.
    # Heavy tier (own multicast bridge topology).
    ("libp2p-lan-share-zeroconfig", scenario_libp2p_lan_share_zeroconfig),
    # TASK-276 AC#4: cross-host SERVING. Two --profile lan-share daemon-libp2p nodes on distinct
    # private container IPs: server A seeds the target on an EXPLICIT private-LAN --libp2p-listen (the
    # guard admits it), consumer B discovers A over profile-default mDNS and peer-fetches
    # FROM A cross-host (0 upstream NAR egress). Negative control: a lan-share with a
    # wildcard/global --libp2p-listen fails loud (relax admits ONLY provably-private ranges). Heavy
    # tier (own multicast bridge topology). Complements the unit guard-mutation proofs.
    ("libp2p-lan-share-cross-host-serve", scenario_libp2p_lan_share_cross_host_serve),
    # A PLAIN (no signing key) lan-share peer serves its STORE and pushes store-backed holdings:
    # A warms its /nix/store with the zstd-compressed public target via announce-after-fetch,
    # then B's compressed narinfo is rewritten to raw and the NAR comes from A with ZERO
    # origin NAR bytes. Heavy tier (own multicast bridge topology).
    (
        "libp2p-lan-share-store-serve-compressed",
        scenario_libp2p_lan_share_store_serve_compressed,
    ),
    # TASK-280 AC#4: the dual-homed-bridge egress-transitivity NEGATIVE CONTROL. TWO podman nets
    # (LAN 10.211.34.0/24 + PUBLIC 203.0.113.0/24): P `--profile lan-share` seeds K on the LAN, X is
    # a dual-homed standard `v1` bridge P meets over mDNS, P_pub is a PUBLIC `v1` leech bootstrapped
    # to X. SYSTEM bites: KEY leg (scope split -> get_providers(K) empty), END-TO-END (P_pub gets K
    # from public upstream, never from P), and (c) SERVE (P's deterministic LAN-CONFINED serve-gate
    # disclosure). VALIDATED + a CI gate (its own e2e job): reverting ONLY the scope split
    # positively logs the Kad provider-discovery leak and yields pub upstream.nar=0 (RED-at-HEAD ->
    # GREEN, codex-verified).
    # HONEST CAVEAT — the scope-split KEY+END-TO-END legs (+ (c)'s presence disclosure) are the
    # load-bearing SYSTEM bites. TASK-282 AC#1 (codex re-gated 2026-08-21) de-decorated the rest:
    # (d) the DIAL leg had TWO dead observers — the tcpdump sidecar (tcpdump excluded from the image)
    # AND a vacuous `"203.0.113." not in P.log` predicate (dial paths emit no address-bearing log) —
    # BOTH removed; (b) the identify oracle DUPLICATED the DIAL predicate and could not
    # deterministically fire (P never connects to cross-scope X) -> dropped in favour of the unit bites
    # at the production `identify_admitted_addresses`. The DIAL + cross-scope-identify system bites are
    # genuinely hard here (entangled layered defenses; needs a multi-mitigation revert + rebuild) and
    # are tracked in TASK-295. Heavy tier (two-network dual-homed topology).
    ("libp2p-lan-share-isolation-bridge", scenario_libp2p_lan_share_isolation_bridge),
    # TASK-282 AC#5: adversarial/pathological/soak negative-control breadth (FIRST slice).
    # Heavy multi-container topologies; each runs as its own CI e2e job.
    # (1) a BOUNDED concurrency soak of the libp2p peer-serve path (coordinate TASK-14/247):
    #     SOAK_N overlapping clients served byte-identically with 0 upstream egress; the
    #     kill-P control (0 -> >=1 upstream) is the deterministic peer-serve-load-bearing bite.
    # (2) a DEAD-HOLDER pathological (coordinate TASK-43): P announces + converges, then its
    #     PROCESS is killed; C discovers the STALE record, folds to a bounded upstream
    #     fallback (byte-identical, never a wrong byte). Attributed by mutation to the
    #     peer_source fold (Unreachable->TooLarge reddens the end-to-end build oracle).
    ("libp2p-concurrency-soak", scenario_libp2p_concurrency_soak),
    ("libp2p-dead-holder", scenario_libp2p_dead_holder),
    # TASK-62 AC#3 MERGE-GATE (inc2, verification-first): kill peer A during a real libp2p
    # /nar fetch of the 110 MiB `big` NAR and prove B's build STILL succeeds with an
    # absent-or-correct (never wrong) store path. Built NOW against the BUFFERING serve path
    # (survives via the invisible S2 fallback). DIRECT evidence: this kill lands PRE-HEAD (a
    # fresh failure before B has a COMPLETE /nar/4 header, so B commits no HTTP 200); it proves
    # peer-path build-survival, NOT the committed-head mid-body Nix-retry (that is
    # nix-midbody-abort-retry's job). Heavy tier (110 MiB store-realise + two peer serves); a CI
    # gate as its own e2e job: `just e2e-scenario libp2p-peer-kill-mid-nar`.
    ("libp2p-peer-kill-mid-nar", scenario_libp2p_peer_kill_mid_nar),
    # TASK-43 pathological suite v1 - SLOW-HIT (the one cell not already landed
    # whole-system by `libp2p-dead-holder` (dead-holder) / `libp2p-mdns-bootstrap` +
    # `measure-discovery-latency` (cold-start)): a peer that accepts, sends its complete
    # /nar/4 header, then STALLS MID-BODY (cgroup freeze, no RST/FIN). WEAK invariant
    # (bounded time over a FAULT-OFF baseline cell, never wrong bytes, clean store) + the
    # cost profile into evidence/task-43/ (the TASK-44 policy feed). NOT covered anywhere
    # yet: NAT/relay, thundering herd, lying claim, seeder churn (wave-2b / TASK-79), and
    # the committed-head mid-body Nix-retry on the peer wire (TASK-301).
    ("libp2p-peer-stall-mid-body", scenario_libp2p_peer_stall_mid_body),
]


# ---- preflight, image, runner ----------------------------------------------


def preflight_gate(out_root: Path | None = None) -> None:
    """Run the fail-closed fixture gate BEFORE serving anything (round-2 deep-
    gate finding: never serve an unverified tree). --skip-determinism because
    the blob/sig/bite verification is what "unverified tree" means here;
    regeneration determinism is separately gated by `just fixtures-large`, which
    `just e2e-scenario` depends on.

    `out_root` MUST be the SAME publication root the caller then MEASURES/SERVES:
    a report that verifies the default tree but measures a custom `--out` tree is
    a provenance lie (codex finding). When given, it is threaded to
    `check-fixtures --out` so the VERIFIED tree is the MEASURED tree."""
    script = Path(__file__).resolve().parent / "check-fixtures.py"
    argv = [sys.executable, str(script), "--require-tier", "full", "--skip-determinism"]
    if out_root is not None:
        argv += ["--out", str(out_root)]
    result = subprocess.run(argv, check=False)
    if result.returncode != 0:
        die(
            "check-fixtures gate failed - refusing to serve/measure an unverified "
            f"fixture tree at {out_root or 'fixtures/out'} (exit {result.returncode}). "
            "Run `just fixtures-large`."
        )


def load_image() -> str:
    """Build the e2e image and load it into podman, tagged by its store hash so
    reruns skip the load."""
    built = (
        run(["nix", "build", ".#e2e-image", "--no-link", "--print-out-paths"])
        .stdout.strip()
        .splitlines()
    )
    if not built:
        die("nix build .#e2e-image produced no output path")
    tarball = built[-1]
    tag = Path(tarball).name.split("-", 1)[0]
    ref = f"{IMAGE_REPO}:{tag}"
    pm = podman()
    if run([pm, "image", "exists", ref], check=False).returncode == 0:
        return ref
    loaded = run([pm, "load", "-i", tarball])
    # The flake leaves the image tag unset, so nixpkgs derives it from the content
    # and the loaded name is unique to this image: a concurrent run loading a
    # different build cannot retarget it before we tag (a fixed `:latest` could).
    names = re.findall(r"Loaded image(?:\(s\))?: *(\S+)", loaded.stdout + loaded.stderr)
    if not names:
        die(f"podman load printed no image name: {loaded.stdout} {loaded.stderr}")
    name = names[-1]
    run([pm, "tag", name, ref])
    return ref


def cleanup_pods(reason: str = "", label: str = PROJECT_LABEL) -> int:
    """Remove every pod/container/network carrying `label` (the Ctrl-C leak trap and
    `e2e-clean`). The default is THIS run's label, so a concurrent run's objects
    are never touched; LABEL_KEY alone matches every run. Never touches the fixture
    tree, which the generator owns."""
    pm = podman()
    removed = 0
    listing = run(
        [pm, "pod", "ps", "--filter", f"label={label}", "-q"], check=False
    ).stdout.split()
    for pod_id in listing:
        run([pm, "pod", "rm", "-f", pod_id], check=False)
        removed += 1
    # Any stray labelled containers not in a pod (the S7 separate-netns topology
    # runs its daemons as standalone --network containers, not pod members).
    stray = run(
        [pm, "ps", "-a", "--filter", f"label={label}", "-q"], check=False
    ).stdout.split()
    for cid in stray:
        run([pm, "rm", "-f", cid], check=False)
    # Labelled networks (the S7 separate-netns topology creates two bridge
    # networks per arm). Removed AFTER the containers that attach to them, so the
    # rm cannot fail on an in-use network. Label-scoped like everything else here.
    nets = run(
        [pm, "network", "ls", "--filter", f"label={label}", "-q"], check=False
    ).stdout.split()
    for net in nets:
        run([pm, "network", "rm", "-f", net], check=False)
    if reason:
        print(f"e2e-clean: removed {removed} pod(s) {reason}")
    return removed


def prune_images_and_volumes() -> None:
    """Prune dangling podman images + unused volumes (TASK-54 AC#1).

    Called ONLY from the `--clean` CLI path, never from `cleanup_pods` (which runs
    BETWEEN scenarios, where pruning would delete the very image the next scenario
    needs). `image prune` (no `-a`) removes only DANGLING images - untagged layers
    orphaned by a rebuilt e2e image - so a still-referenced image is never touched;
    a fresh `just e2e-scenario` reloads its image regardless. Rootless podman scopes both to
    THIS user's objects. Podman prints the bytes it reclaimed."""
    pm = podman()
    print("e2e-clean: pruning dangling images")
    run([pm, "image", "prune", "-f"], check=False)
    print("e2e-clean: pruning unused volumes")
    run([pm, "volume", "prune", "-f"], check=False)


def run_scenarios(ctx: Ctx, selected) -> int:
    if not selected:
        # Fail-closed honesty: a harness with nothing to run is a stub.
        print(STUB_MARKER)
        return 1
    print(f"e2e: {len(selected)} scenarios registered")
    results: list[tuple[str, bool, list[Check], float]] = []
    for name, fn in selected:
        print(f"\n=== scenario: {name} ===")
        checks: list[Check] = []
        started = time.monotonic()
        try:
            fn(ctx, make_expect(checks))
        except HarnessError:
            # A die() inside a scenario is fatal to the whole run, exactly as when
            # it sys.exit'd: propagate to the top-level translation, which
            # reproduces the historical exit code. MUST precede `except Exception`
            # (HarnessError is a RuntimeError) or a die would be demoted to a
            # per-scenario check failure and `just e2e-scenario` would not exit 2.
            raise
        except SystemExit:
            raise
        except Exception as error:  # noqa: BLE001 - a scenario crash is a failure
            checks.append(Check(False, "scenario raised", repr(error)))
        finally:
            cleanup_pods()  # never leak a pod between scenarios
        # Measured INSIDE the cleanup, so a scenario is charged for the pods it
        # leaves behind, so the seconds that size each CI job's timeout come from
        # timings rather than from a guess about which scenario "feels" slow.
        elapsed = time.monotonic() - started
        passed = bool(checks) and all(c.ok for c in checks)
        results.append((name, passed, checks, elapsed))
        for check in checks:
            mark = "ok  " if check.ok else "FAIL"
            extra = f"  [{check.detail}]" if check.detail and not check.ok else ""
            print(f"  {mark} {check.name}{extra}")
        print(f"  => {name}: {'PASS' if passed else 'FAIL'}")

    print("\n=== summary ===")
    all_pass = True
    for name, passed, checks, elapsed in results:
        n_ok = sum(1 for c in checks if c.ok)
        print(
            f"  {'PASS' if passed else 'FAIL'} {name} "
            f"({n_ok}/{len(checks)} checks, {elapsed:.1f}s)"
        )
        all_pass = all_pass and passed
    total = sum(elapsed for _, _, _, elapsed in results)
    print(f"  ---- {len(results)} scenarios, {total:.1f}s total")
    print(f"\ne2e: {'ALL SCENARIOS PASSED' if all_pass else 'FAILURES PRESENT'}")
    return 0 if all_pass else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clean", action="store_true", help="tear down pods and exit")
    parser.add_argument("--list", action="store_true", help="list scenarios and exit")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run the pure no-injection oracle BITE self-test (no containers) and exit",
    )
    parser.add_argument(
        "--only",
        action="append",
        default=[],
        help="run only this scenario (repeatable)",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=fx.repo_root() / "fixtures" / "out",
        help="fixture publication root",
    )
    args = parser.parse_args()

    if args.self_test:
        # Bounded, container-free harness self-tests.
        for fn in (
            no_injection_self_test,
            explicit_barrier_self_test,
            peer_kill_trigger_self_test,
            narinfo_hold_kill_self_test,
            substituter_errors_config_self_test,
        ):
            rc = fn()
            if rc != 0:
                return rc
        return 0

    if args.list:
        for name, _ in SCENARIOS:
            print(name)
        return 0
    if args.clean:
        # A named run (CI's after_script) removes only its own objects; without
        # NIX_P2P_E2E_RUN_ID this is the manual sweep of every run, plus the prune
        # (which would also hit other users of this podman, so never per run).
        if RUN_ID:
            cleanup_pods(f"(--clean, run {RUN_ID})")
        else:
            cleanup_pods("(--clean, all runs)", label=LABEL_KEY)
            prune_images_and_volumes()
        return 0

    preflight_gate()
    fixtures = resolve_fixtures(args.out.resolve())
    image = load_image()
    cleanup_pods()  # clear stale pods from a crashed prior run with this run id
    cleanup_pods(label=PORTS_LABEL)  # and a dead run's pods still holding our ports

    scratch = private_scratch("e2e")
    ctx = Ctx(podman=podman(), image=image, fixtures=fixtures, scratch=scratch)

    selected = SCENARIOS
    if args.only:
        wanted = set(args.only)
        selected = [(n, f) for n, f in SCENARIOS if n in wanted]
        missing = wanted - {n for n, _ in SCENARIOS}
        if missing:
            die(f"unknown scenario(s): {sorted(missing)}", code=2)

    try:
        return run_scenarios(ctx, selected)
    finally:
        cleanup_pods()  # Ctrl-C / exit leak trap
        with contextlib.suppress(OSError):
            shutil.rmtree(scratch)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except HarnessError as err:
        # die() no longer exits the process; translate it back here so the
        # scenario runner keeps its historical contract (e.g. an unknown --only
        # scenario -> the single `e2e: FATAL` line + exit 2). This is the one
        # place `just e2e-scenario` turns a Pod-seam failure into a process exit.
        print(f"e2e: FATAL - {err}", file=sys.stderr)
        sys.exit(err.code)
    except KeyboardInterrupt:
        cleanup_pods("(interrupted)")
        sys.exit(130)
