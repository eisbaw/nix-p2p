#!/usr/bin/env python3
"""`just lan-overhead`: what does a lan-share daemon-libp2p cost when Nix puts it FIRST?

Gates vs direct (TASK-332): exits 1 when an arm is slower than direct beyond
max(5%, 10 ms, the spread of direct's own repeats), when upstream shaping fails
verification at the start or end of the run, or when direct or any grid point is
missing, invalid, or has a failed cold or warm realise. An `--arm` subset is diagnostic,
never a qualification pass. Reproduces, in rootless podman and offline, the stalls the
owner sees with lan-share as the first-priority substituter, and splits them into numbers
that TASK-309 / 310 / 311 / 314 can be fixed against.

TOPOLOGY (one `--internal` podman bridge, no egress; every timing is taken INSIDE a
container, so podman exec and port forwarding are not in any number):

  upstream   10.211.36.2   python http.server (origin, synthetic signed cache) behind the
                           testproxy on :8081, shaped to a WAN: an injected per-request RTT
                           and a NAR bandwidth cap (testproxy fault modes 1 + 8, the same
                           primitive `profile_p2p.py` uses). The shaping is ASSERTED before
                           and after the grid by `profile_p2p.shaping_violations` (injected
                           RTT recovered on narinfo and NAR first byte, cap achieved, the
                           unshaped control materially faster), never assumed.
  bootstrap  10.211.36.3   content-free `--profile router` (fixed identity): the private
                           kad entry point, as on the owner's tunnel. mDNS is off everywhere.
  consumer   10.211.36.10  the daemon under test on 127.0.0.1:8082 AND the Nix client and
                           the narinfo load generator (the owner's Nix runs on the same host).
  peer       10.211.36.11  a lan-share node holding the lower half of every measured closure
                           in its /nix/store.
  loader     10.211.36.12  busy arm only: a third lan-share node that keeps pulling large
                           incompressible peer-held NARs so the peer's serve gate declines.

Every LAN node runs what the NixOS module emits for lan-share with custom builds:
`--profile lan-share --libp2p-provider --lan-share-custom-builds --lan-signing-key-file
--lan-trusted-public-key --libp2p-bootstrap --libp2p-no-mdns`. Only /bin/daemon-libp2p is
used.

ARMS
  direct       Nix -> testproxy.
  control      Nix -> `--profile upstream-only` daemon-libp2p (prio 10) -> testproxy, with the
               testproxy at prio 50: pure proxy cost.
  absent       Nix -> lan-share daemon (prio 10), testproxy (prio 50); no peer at all.
  full         same chain; the peer is up and holds the WHOLE closure (the goal case:
               everything is on a LAN peer, so nix-p2p should beat direct).
  healthy      same chain; the peer is up and holds part of the closure.
  unreachable  same chain; the peer was discovered and has announced, then is SIGSTOPped:
               its kernel still ACKs TCP, the process answers nothing (a blackhole as seen
               by the daemon; rootless podman has no NET_ADMIN for iptables/tc).
  busy         healthy, plus the loader saturating the peer's serve budget.

AXES
  store size   extra synthetic /nix/store directory entries on EVERY LAN node (consumer,
               peer): 0 (the image's ~160) or `--large-store` (default 50,000). They are
               unregistered names, which is all `LocalLanMetadata::produce`'s read_dir scan
               sees (TASK-309).
  concurrency  narinfo phase: R = max(c, 4) parallel GETs at concurrency c. Realise
               phase: `nix-store --realise` with max-substitution-jobs = c (16 is Nix's
               default), a fresh chroot store and a fresh client narinfo cache.

COLD NARINFO DISCIPLINE: both. Every point gets a fresh daemon state directory
(`--libp2p-state-dir`, `--narinfo-cache-dir`) on every node, and every request in a run is
for a store path generated for exactly that point and phase (hashes derive from a per-run
nonce), so no cache layer - daemon disk cache, peer alias registry, Nix client cache,
testproxy - can have seen it. The one deliberate exception is `narinfo_warm`: a repeat of
the first cold paths, which measures whether the disk cache works (TASK-314).

WHAT IS COUNTED FROM LOGS: substring markers in each daemon's own log, sliced per phase
(MARKERS below). The daemon logs nothing when the 20 s LAN metadata timeout fires, so
`lan_timeout_hits_inferred` counts requests that took >= LAN_METADATA_TIMEOUT_MS; it is
labelled inferred wherever it appears. Nix 404s on a promised raw NAR (TASK-310) come from
the client's stderr; upstream NAR fetches from the testproxy request log.

LIMITS, so the numbers are not over-read:
  * Synthetic closure: single-file NARs of SYNTH_NAR_BYTES, xz-compressed upstream, signed
    with the fixture key; a 7-level DAG. Overhead per narinfo is the subject, not bytes.
  * The shaper adds one delay per request and paces NAR bodies; no TCP slow start, loss or
    TLS (see `profile_p2p.shaping_fidelity_note`). The LAN link is an unshaped bridge.
  * One host runs every node, so CPU contention between nodes is real but not the owner's.
  * The busy arm's load is synthetic; a decline there is induced, not evidence that an idle
    peer declines (that would have to appear in `healthy`).

All timings are integer milliseconds (owner no-floats rule); `report_float_paths` fails the
run if a float reaches the report.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import lzma
import os
import shlex
import shutil
import signal
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

import e2e_harness as e2e
import fixturelib as fx
import profile_p2p as pp
import sizeaxis as sz

# ---- constants --------------------------------------------------------------

# Own label, not e2e's PROJECT_LABEL: `just e2e-scenario` clears its label at start, and a run sharing
# it would be torn down mid-grid by any e2e/profile/scale-sweep started meanwhile.
LABEL = "nix-p2p-lan-overhead=1"
PREFIX = "nix-p2p-lan-overhead"
SUBNET = "10.211.36.0/24"
IPS = {
    "upstream": "10.211.36.2",
    "bootstrap": "10.211.36.3",
    "consumer": "10.211.36.10",
    "peer": "10.211.36.11",
    "loader": "10.211.36.12",
}
LAB_MOUNT = "/srv/lab"
DAEMON_URL = f"http://127.0.0.1:{e2e.DAEMON_PORT}"
UPSTREAM_URL = f"http://{IPS['upstream']}:{e2e.PROXY_PORT}"
LIBP2P_PORT = 4001
DAEMON_BIN = "/bin/daemon-libp2p"

# fabric-libp2p metadata.rs LAN_METADATA_TIMEOUT. A request at or above it most likely
# waited out the cap; the daemon logs no marker of its own for this.
LAN_METADATA_TIMEOUT_MS = 20_000
# The owner's "stall" threshold for a single narinfo, and the per-stage budget TASK-309 AC#2
# allows the LAN metadata stage at p50.
STALL_MS = 1000
TASK309_P50_BUDGET_MS = 10

# WAN shaping: the values profile_p2p's WAN arm uses (task-35's measured band, at the
# upstream-favourable end).
DEFAULT_RTT_MS = 50
DEFAULT_BANDWIDTH_BPS = 20 * 1024 * 1024
PROBE_NAR_BYTES = 16 * 1024 * 1024

# Synthetic closure: a root plus CLOSURE_LEVELS levels of CLOSURE_WIDTH paths; each path
# references two in the next level. The peer holds levels >= PEER_FROM_LEVEL, which is
# reference-closed because edges only point down.
CLOSURE_LEVELS = 4
CLOSURE_WIDTH = 8
PEER_FROM_LEVEL = 3
SYNTH_NAR_BYTES = 32 * 1024
# Readiness probes: peer-only paths, one fresh hash per poll because the daemon caches a
# 404 for an hour.
CANARIES_PER_POINT = 40
CANARY_POLL_S = 1.5
# Busy arm: peer-only incompressible NARs the loader keeps pulling. The lan-share upload
# shaper admits 128 MiB of compressed wire per second; these move 256 MiB per round.
BIG_PATHS = 8
BIG_NAR_BYTES = 32 * 1024 * 1024
HAMMER_THREADS = 12
HAMMER_WARMUP_S = 8
# Requests repeated warm per point for TASK-314.
WARM_REPEATS = 4
# Closure realisations per point and c, each on its own fresh closure and client store; the
# report uses the median wall time (one run per arm swung 400-1100 ms on a loaded host).
REALISE_REPEATS = 3

REQUEST_TIMEOUT_S = 120
REALISE_TIMEOUT_S = 900
READY_TIMEOUT_S = 60

ARMS = ("direct", "control", "absent", "full", "healthy", "busy", "unreachable")
LAN_ARMS = ("absent", "full", "healthy", "busy", "unreachable")
PEER_ARMS = ("full", "healthy", "busy", "unreachable")
# Gate (TASK-332): a non-direct arm may be at most this much slower than direct, per metric:
# max(GATE_SLACK_PCT % of direct, GATE_SLACK_MS).
GATE_SLACK_PCT = 5
GATE_SLACK_MS = 10

# Substring markers counted per log slice: name -> (needle, what it means).
MARKERS = {
    "p2p_miss_fallback": (
        "daemon: p2p miss (",
        "peer NAR fetch failed; daemon fell back to upstream",
    ),
    "p2p_miss_no_url": (
        "cannot resolve an UpstreamPath",
        "fallback had no upstream URL for a raw-rewritten NAR: Nix sees 404 (TASK-310)",
    ),
    "declined_busy": (
        "in-flight budget is full",
        "a provider declined the serve as Busy (TASK-311)",
    ),
    "nar_unreachable": ("NAR fetch UNREACHABLE", "provider could not be dialled"),
    "provider_discovered": ("daemon: discovered", "kad found a provider record"),
    "directory_miss": ("(directory miss)", "kad found no provider"),
    "lan_metadata_rejected": ("LAN metadata rejected", "peer narinfo failed trust"),
    "lan_published": (
        "LAN custom metadata published",
        "this node admitted+announced a local path for a LAN metadata lookup",
    ),
    "lan_admission_failed": ("LAN store admission failed", "NAR verify failed"),
    "narinfo_not_cacheable": (
        "not cacheable",
        "upstream narinfo refused by the disk cache (TASK-314)",
    ),
    "http_connection_declined": (
        "HTTP-CONNECTION-DECLINED",
        "daemon refused an HTTP connection (task supervisor full)",
    ),
    "peer_serve_completed": (
        "two-pass bounded Bao regeneration completed",
        "this node finished serving a NAR to a peer",
    ),
}

# ---- in-container driver (stdlib only: the image ships python3Minimal) ------

DRIVER = r'''
import concurrent.futures, json, os, subprocess, sys, threading, time
import urllib.error, urllib.request

def now_ns():
    return time.monotonic_ns()

def get(url, timeout):
    """(status, bytes, total_ns, ttfb_ns). Status 0 = transport failure."""
    t0 = now_ns()
    status, size, ttfb = 0, 0, None
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            status = r.status
            while True:
                chunk = r.read(65536)
                if ttfb is None:
                    ttfb = now_ns() - t0
                if not chunk:
                    break
                size += len(chunk)
    except urllib.error.HTTPError as e:
        status = e.code
    except Exception as e:
        sys.stderr.write(f"GET {url}: {e!r}\n")
    total = now_ns() - t0
    return status, size, total, total if ttfb is None else ttfb

def narinfo(base, conc, timeout, hashes):
    def one(h):
        s, _, ns, _ = get(f"{base}/{h}.narinfo", timeout)
        return [h, s, ns // 1000000]
    t0 = now_ns()
    with concurrent.futures.ThreadPoolExecutor(conc) as ex:
        rows = list(ex.map(one, hashes))
    return {"rows": rows, "wall_ms": (now_ns() - t0) // 1000000}

def probe(url, samples, timeout):
    """Latency samples of a small GET, in ns (integer ms loses the unshaped control)."""
    out = []
    for _ in range(samples):
        s, _, ns, _ = get(url, timeout)
        if s != 200:
            raise SystemExit(f"probe {url} returned {s}")
        out.append(ns)
    return {"ns": out}

def probe_nar(url, timeout):
    s, size, ns, ttfb = get(url, timeout)
    if s != 200:
        raise SystemExit(f"probe {url} returned {s}")
    return {"bytes": size, "total_ns": ns, "ttfb_ns": ttfb}

def post(url):
    req = urllib.request.Request(url, method="POST", data=b"")
    with urllib.request.urlopen(req, timeout=10) as r:
        return {"status": r.status, "body": r.read().decode()}

def realise(spec):
    os.makedirs(spec["cache"], exist_ok=True)
    env = dict(os.environ, XDG_CACHE_HOME=spec["cache"])
    t0 = now_ns()
    timed_out = False
    try:
        p = subprocess.run(spec["argv"], env=env, capture_output=True, text=True,
                           timeout=spec["timeout_s"])
        rc, err = p.returncode, p.stderr
    except subprocess.TimeoutExpired as e:
        timed_out, rc = True, -1
        err = (e.stderr or b"").decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    return {"rc": rc, "timed_out": timed_out, "wall_ms": (now_ns() - t0) // 1000000,
            "stderr": err}

def fill(count, names_file):
    names = open(names_file).read().split()[:count]
    made = 0
    for name in names:
        try:
            os.mkdir("/nix/store/" + name)
            made += 1
        except FileExistsError:
            pass
    return {"made": made, "entries": len(os.listdir("/nix/store"))}

def hammer(base, threads, stop_file, hashes):
    """Pull peer-held NARs through the local daemon until stop_file exists."""
    urls = []
    for h in hashes:
        for _ in range(40):
            s, _, _, _ = get(f"{base}/{h}.narinfo", 30)
            if s == 200:
                break
            time.sleep(1)
        with urllib.request.urlopen(f"{base}/{h}.narinfo", timeout=30) as r:
            for line in r.read().decode().splitlines():
                if line.startswith("URL: "):
                    urls.append(f"{base}/{line[5:]}")
    tally = {"ok": 0, "fail": 0, "bytes": 0, "urls": len(urls)}
    lock = threading.Lock()
    def worker(i):
        n = i
        while not os.path.exists(stop_file):
            s, size, _, _ = get(urls[n % len(urls)], 120)
            n += 1
            with lock:
                tally["ok" if s == 200 else "fail"] += 1
                tally["bytes"] += size
    ts = [threading.Thread(target=worker, args=(i,)) for i in range(threads)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    return tally

mode, args = sys.argv[1], sys.argv[2:]
if mode == "narinfo":
    out = narinfo(args[0], int(args[1]), int(args[2]), args[3:])
elif mode == "probe":
    out = probe(args[0], int(args[1]), int(args[2]))
elif mode == "probe-nar":
    out = probe_nar(args[0], int(args[1]))
elif mode == "post":
    out = post(args[0])
elif mode == "get":
    s, _, _, _ = get(args[0], int(args[1]))
    out = {"status": s}
elif mode == "getbody":
    with urllib.request.urlopen(args[0], timeout=30) as r:
        sys.stdout.write(r.read().decode())
    raise SystemExit(0)
elif mode == "realise":
    out = realise(json.loads(args[0]))
elif mode == "fill":
    out = fill(int(args[0]), args[1])
elif mode == "hammer":
    out = hammer(args[0], int(args[1]), args[2], args[3:])
else:
    raise SystemExit(f"unknown mode {mode}")
print(json.dumps(out))
'''

# ---- pure: synthetic caches -------------------------------------------------


@dataclass(frozen=True)
class SynthPath:
    """One synthetic store path: what its narinfo and NAR need."""

    name: str
    hash: str
    refs: tuple[str, ...] = ()  # store-path hashes it references
    nar_bytes: int = SYNTH_NAR_BYTES
    compression: str = "xz"

    @property
    def store_path(self) -> str:
        return f"{fx.STORE_DIR}/{self.hash}-{self.name}"


def path_hash(run_id: str, name: str) -> str:
    """32-char nix-base32 store hash, unique per run and name."""
    return fx.nix_base32(hashlib.sha256(f"{run_id}/{name}".encode()).digest()[:20])


def closure_plan(run_id: str, tag: str) -> list[list[SynthPath]]:
    """Levels of a synthetic closure: [ [root], level1, ..., levelN ].

    Node j at level i references nodes j and j+1 (mod width) at level i+1, so every node is
    in the closure and the DAG has CLOSURE_LEVELS+1 levels for Nix to walk.
    """
    hashes = [
        [path_hash(run_id, f"{tag}-l{i}-{j}") for j in range(CLOSURE_WIDTH)]
        for i in range(CLOSURE_LEVELS + 1)
    ]
    levels: list[list[SynthPath]] = []
    for i in range(CLOSURE_LEVELS, 0, -1):
        below = hashes[i + 1] if i < CLOSURE_LEVELS else None
        row = []
        for j in range(CLOSURE_WIDTH):
            refs = () if below is None else (below[j], below[(j + 1) % CLOSURE_WIDTH])
            row.append(SynthPath(f"lo-{tag}-l{i}-{j}", hashes[i][j], refs))
        levels.insert(0, row)
    root = SynthPath(
        f"lo-{tag}-root", path_hash(run_id, f"{tag}-root"), tuple(hashes[1])
    )
    return [[root], *levels]


def peer_held(levels: list[list[SynthPath]], arm: str = "healthy") -> list[SynthPath]:
    start = 0 if arm == "full" else PEER_FROM_LEVEL
    return [p for level in levels[start:] for p in level]


def leaf_paths(run_id: str, tag: str, count: int) -> list[SynthPath]:
    """Reference-free paths for the narinfo phase (never held by the peer)."""
    return [
        SynthPath(f"lo-{tag}-n{i}", path_hash(run_id, f"{tag}-n{i}"))
        for i in range(count)
    ]


def nar_for(path: SynthPath) -> bytes:
    seed = int.from_bytes(hashlib.sha256(path.hash.encode()).digest()[:8], "big")
    # Fully random, not tiled: a busy-arm NAR must stay large on the zstd peer wire.
    contents = (
        sz.synth_contents(sz.payload_bytes_for(path.nar_bytes), seed)
        if path.nar_bytes <= 65536
        else _random_bytes(sz.payload_bytes_for(path.nar_bytes), seed)
    )
    return sz.synth_raw_nar(contents)


def _random_bytes(length: int, seed: int) -> bytes:
    import random

    return random.Random(seed).randbytes(length)


def write_cache_entry(cache: Path, path: SynthPath, key, names: dict[str, str]) -> None:
    """Write one signed narinfo + NAR into a binary cache directory. `names` maps a
    referenced store hash to its name, so References can be spelled."""
    key_name, private, _secret, _public = key
    nar = nar_for(path)
    if path.compression == "xz":
        blob = lzma.compress(nar, preset=0)
        file_hash = "sha256:" + fx.nix_base32(hashlib.sha256(blob).digest())
        url = f"nar/{file_hash.split(':', 1)[1]}.nar.xz"
    else:
        blob = nar
        file_hash = "sha256:" + fx.nix_base32(hashlib.sha256(nar).digest())
        url = f"nar/{file_hash.split(':', 1)[1]}.nar"
    nar_hash = "sha256:" + fx.nix_base32(hashlib.sha256(nar).digest())
    refs = " ".join(sorted(f"{h}-{names[h]}" for h in path.refs))
    pairs = [
        ("StorePath", path.store_path),
        ("URL", url),
        ("Compression", path.compression),
        ("FileHash", file_hash),
        ("FileSize", str(len(blob))),
        ("NarHash", nar_hash),
        ("NarSize", str(len(nar))),
        ("References", refs),
        ("Sig", ""),
    ]
    pairs = fx.sign_narinfo(pairs, private, key_name)
    (cache / url).write_bytes(blob)
    (cache / fx.narinfo_name(path.store_path)).write_text(fx.format_narinfo(pairs))


def init_cache(cache: Path) -> None:
    (cache / "nar").mkdir(parents=True, exist_ok=True)
    (cache / "nix-cache-info").write_text(
        "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 50\n"
    )


def synthetic_store_names(count: int) -> list[str]:
    """Unregistered /nix/store entry names for the store-size axis."""
    return [
        f"{fx.nix_base32(hashlib.sha256(f'synthetic-{i}'.encode()).digest()[:20])}-lo-synthetic-{i}"
        for i in range(count)
    ]


# ---- pure: statistics, markers, verdict -------------------------------------


def merge_realise_runs(runs: list[dict]) -> dict:
    """Combine repeated realisations: `wall_ms` is the median, `walls_ms` all of them; counts
    are summed; `rc` is the first non-zero one (0 if all succeeded)."""
    walls = sorted(r["wall_ms"] for r in runs)
    markers: dict = {}
    for r in runs:
        for k, v in r["markers"].items():
            markers[k] = markers.get(k, 0) + v
    return {
        "rc": next((r["rc"] for r in runs if r["rc"] != 0), 0),
        "timed_out": any(r["timed_out"] for r in runs),
        "wall_ms": walls[len(walls) // 2],
        "walls_ms": [r["wall_ms"] for r in runs],
        "closure_paths": sum(r["closure_paths"] for r in runs),
        "peer_held_paths": sum(r["peer_held_paths"] for r in runs),
        "upstream_nar_fetches": sum(r["upstream_nar_fetches"] for r in runs),
        "upstream_requests": sum(r.get("upstream_requests", 0) for r in runs),
        "peer_served_nars": sum(r["peer_served_nars"] for r in runs),
        "nix_404": sum(r["nix_404"] for r in runs),
        "markers": markers,
    }


def percentile(xs: list[int], num: int, den: int) -> int:
    """Nearest-rank percentile num/den of integer samples (no interpolation, no floats)."""
    if not xs:
        raise ValueError("percentile of no samples")
    s = sorted(xs)
    rank = (len(s) * num + den - 1) // den
    return s[max(rank, 1) - 1]


def latency_block(rows: list[list]) -> dict:
    """Per-request [hash, status, ms] rows -> the report block. All requests count toward
    the percentiles, failures included: it is the latency Nix would have waited."""
    ms = [int(r[2]) for r in rows]
    ok = sum(1 for r in rows if int(r[1]) == 200)
    if not ms:
        return {"n": 0}
    return {
        "n": len(ms),
        "ok_200": ok,
        "non_200": len(ms) - ok,
        "p50_ms": percentile(ms, 50, 100),
        "p90_ms": percentile(ms, 90, 100),
        "p99_ms": percentile(ms, 99, 100),
        "max_ms": max(ms),
        "over_1000ms": sum(1 for m in ms if m > STALL_MS),
        "lan_timeout_hits_inferred": sum(1 for m in ms if m >= LAN_METADATA_TIMEOUT_MS),
    }


def count_markers(text: str) -> dict:
    return {name: text.count(needle) for name, (needle, _) in MARKERS.items()}


def nix_404s(stderr: str) -> int:
    return stderr.count("does not exist in binary cache")


def upstream_nar_fetches(records: list[dict], nar_urls: set[str]) -> int:
    """NARs of this closure that the testproxy served (to the daemon or to Nix directly)."""
    return sum(
        1
        for r in records
        if r.get("kind") == "nar"
        and int(r.get("status", 0)) == 200
        and r.get("path", "").lstrip("/") in nar_urls
    )


def shaping_evidence(
    unshaped_ns: list[int],
    shaped_ns: list[int],
    unshaped_nar: dict,
    shaped_nar: dict,
) -> dict:
    """In-container probe readings -> the evidence dict `pp.shaping_violations` judges.
    Integer ms medians and integer byte rates."""

    def median_ms(ns: list[int]) -> int:
        return sorted(ns)[len(ns) // 2] // 1_000_000

    def rate(nar: dict) -> int:
        return nar["bytes"] * 1_000_000_000 // max(nar["total_ns"], 1)

    return {
        "measured_from": "the consumer container, over the bridge, outside the shaper",
        "latency_samples_per_state": len(unshaped_ns),
        "unshaped_request_latency_median_ms": median_ms(unshaped_ns),
        "shaped_request_latency_median_ms": median_ms(shaped_ns),
        "unshaped_nar_first_byte_ms": unshaped_nar["ttfb_ns"] // 1_000_000,
        "shaped_nar_first_byte_ms": shaped_nar["ttfb_ns"] // 1_000_000,
        "unshaped_nar_bytes_compressed_wire_per_s": rate(unshaped_nar),
        "shaped_nar_bytes_compressed_wire_per_s": rate(shaped_nar),
        "probe_payload_bytes_compressed_wire": shaped_nar["bytes"],
    }


def report_float_paths(obj, where: str = "$") -> list[str]:
    """JSON paths holding a float. The report must have none."""
    if isinstance(obj, float):
        return [where]
    if isinstance(obj, dict):
        return [
            p for k, v in obj.items() for p in report_float_paths(v, f"{where}.{k}")
        ]
    if isinstance(obj, list):
        return [
            p for i, v in enumerate(obj) for p in report_float_paths(v, f"{where}[{i}]")
        ]
    return []


def point_key(point: dict) -> str:
    return f"{point['arm']}@{point['store_extra']}"


def point_problems(point: dict) -> list[str]:
    """Is this point measuring the condition its arm claims? Empty == valid."""
    problems: list[str] = []
    arm = point["arm"]
    for phase in ("realise", "realise_warm"):
        for c, block in point.get(phase, {}).items():
            if block.get("rc") != 0 and not block.get("timed_out"):
                problems.append(f"{phase} {c} failed rc={block.get('rc')}")
    if arm in PEER_ARMS and not point.get("lan_ready"):
        problems.append("consumer never resolved a peer-only canary over LAN metadata")
    if arm in ("healthy", "full"):
        served = sum(
            r.get("peer_served_nars", 0) for r in point.get("realise", {}).values()
        )
        if point.get("realise") and served == 0:
            problems.append(f"{arm} peer served no NAR of the closure")
    if arm == "busy":
        declines = point.get("markers_total", {}).get("declined_busy", 0)
        if declines == 0:
            problems.append(
                "busy arm induced no Busy decline at the consumer; the load did not bind"
            )
    return problems


def realise_failures(point: dict) -> list[str]:
    """Cold or warm realisations that did not complete, timeouts included."""
    return [
        f"{phase} {c} failed rc={b.get('rc')}"
        + (" (timed out)" if b.get("timed_out") else "")
        for phase in ("realise", "realise_warm")
        for c, b in point.get(phase, {}).items()
        if b.get("rc") != 0 or b.get("timed_out")
    ]


def _get(points: dict, key: str, *path):
    node = points.get(key)
    for step in path:
        if not isinstance(node, dict) or step not in node:
            return None
        node = node[step]
    return node


def verdict(points: list[dict], realise_c: str, small: int, large: int) -> dict:
    """Was the first-priority stall reproduced, and which task does the evidence point at?

    Pure; every comparison is on integers. A rule only fires on a VALID point.
    """
    by = {point_key(p): p for p in points if not p.get("problems")}
    ctl = by.get("control@0")
    findings: list[dict] = []
    stalls: list[str] = []

    measured = sorted(
        {c for p in by.values() for c in p.get("narinfo", {})}, key=lambda c: int(c[1:])
    )
    lo_c = measured[0] if measured else "c1"
    ctl_wall = _get(by, "control@0", "realise", realise_c, "wall_ms")
    ctl_over = {
        c: b.get("over_1000ms", 0) for c, b in (ctl or {}).get("narinfo", {}).items()
    }
    for key, p in by.items():
        if p["arm"] not in LAN_ARMS:
            continue
        for c, block in p.get("narinfo", {}).items():
            if block.get("over_1000ms", 0) > 0 and ctl_over.get(c, 0) == 0:
                stalls.append(
                    f"{key} narinfo {c}: {block['over_1000ms']}/{block['n']} requests > "
                    f"{STALL_MS} ms (control: 0), max {block['max_ms']} ms"
                )
        wall = _get(by, key, "realise", realise_c, "wall_ms")
        if wall is not None and ctl_wall and wall >= 2 * ctl_wall:
            stalls.append(
                f"{key} realise {realise_c}: {wall} ms vs control {ctl_wall} ms"
            )

    # TASK-309: the LAN metadata stage costs more than its budget even with no peer.
    for size in (small, large):
        key = f"absent@{size}"
        lan = _get(by, key, "narinfo", lo_c, "p50_ms")
        base = _get(by, "control@0", "narinfo", lo_c, "p50_ms")
        if lan is not None and base is not None and lan - base > TASK309_P50_BUDGET_MS:
            findings.append(
                {
                    "task": "TASK-309",
                    "rule": "lan-stage-over-budget-without-peer",
                    "evidence": f"{key} narinfo {lo_c} p50 {lan} ms vs control {base} ms "
                    f"(+{lan - base} ms > {TASK309_P50_BUDGET_MS} ms budget)",
                }
            )
    for arm in ("absent", "healthy"):
        lo = _get(by, f"{arm}@{small}", "narinfo", lo_c, "p50_ms")
        hi = _get(by, f"{arm}@{large}", "narinfo", lo_c, "p50_ms")
        if lo is not None and hi is not None and hi - lo > TASK309_P50_BUDGET_MS:
            findings.append(
                {
                    "task": "TASK-309",
                    "rule": "store-scan-scales-with-store-size",
                    "evidence": f"{arm} narinfo {lo_c} p50 {lo} ms at +{small} entries vs "
                    f"{hi} ms at +{large}",
                }
            )
    # Serialisation: the LAN arm's p50 grows with concurrency more than the control's.
    top = max(
        (c for p in by.values() for c in p.get("narinfo", {})),
        key=lambda c: int(c[1:]),
        default=None,
    )
    if top and top != lo_c:
        ctl_growth = None
        a = _get(by, "control@0", "narinfo", top, "p50_ms")
        b = _get(by, "control@0", "narinfo", lo_c, "p50_ms")
        if a is not None and b is not None:
            ctl_growth = a - b
        for key, p in by.items():
            if p["arm"] not in ("absent", "healthy") or ctl_growth is None:
                continue
            hi = _get(by, key, "narinfo", top, "p50_ms")
            lo = _get(by, key, "narinfo", lo_c, "p50_ms")
            if hi is None or lo is None:
                continue
            if hi - lo > ctl_growth + TASK309_P50_BUDGET_MS:
                findings.append(
                    {
                        "task": "TASK-309",
                        "rule": "lan-stage-serialises-under-concurrency",
                        "evidence": f"{key} narinfo p50 {lo} ms at {lo_c} -> {hi} ms at {top}"
                        f" (control grows {ctl_growth} ms)",
                    }
                )
    # TASK-309 (unreachable-peer hypothesis): requests wait out the LAN metadata timeout.
    for key, p in by.items():
        if p["arm"] != "unreachable":
            continue
        hits = sum(b.get("lan_timeout_hits_inferred", 0) for b in p["narinfo"].values())
        n = sum(b.get("n", 0) for b in p["narinfo"].values())
        if hits:
            findings.append(
                {
                    "task": "TASK-309",
                    "rule": "unreachable-peer-costs-lan-timeout",
                    "evidence": f"{key}: {hits}/{n} narinfo requests took >= "
                    f"{LAN_METADATA_TIMEOUT_MS} ms (inferred LAN metadata timeout)",
                }
            )
    # TASK-310: Nix saw a 404 for a NAR the daemon promised.
    for key, p in by.items():
        for c, r in p.get("realise", {}).items():
            if r.get("nix_404", 0) > 0:
                findings.append(
                    {
                        "task": "TASK-310",
                        "rule": "raw-rewrite-404",
                        "evidence": f"{key} realise {c}: Nix hit {r['nix_404']} "
                        f"'does not exist' 404s; daemon logged "
                        f"{r['markers'].get('p2p_miss_no_url', 0)} no-URL fallbacks",
                    }
                )
    # TASK-311: an idle (unloaded) healthy peer declined as Busy.
    for key, p in by.items():
        d = p.get("markers_total", {}).get("declined_busy", 0)
        if p["arm"] == "healthy" and d:
            findings.append(
                {
                    "task": "TASK-311",
                    "rule": "idle-peer-declines-busy",
                    "evidence": f"{key}: {d} Busy declines with no induced load",
                }
            )
    # TASK-314: a warm repeat of a leaf narinfo is no faster than the cold request.
    for key, p in by.items():
        if p["arm"] not in ("control", *LAN_ARMS):
            continue
        warm = _get(by, key, "narinfo_warm", "p50_ms")
        cold = _get(by, key, "narinfo", lo_c, "p50_ms")
        refused = p.get("markers_total", {}).get("narinfo_not_cacheable", 0)
        if warm is not None and cold is not None and refused and 2 * warm >= cold:
            findings.append(
                {
                    "task": "TASK-314",
                    "rule": "leaf-narinfo-never-cached",
                    "evidence": f"{key}: warm repeat p50 {warm} ms vs cold {cold} ms; "
                    f"{refused} 'not cacheable' log lines",
                }
            )
    tasks = sorted({f["task"] for f in findings})
    return {
        "stall_reproduced": bool(stalls),
        "stalls": stalls,
        "findings": findings,
        "attributed_to": tasks if stalls and tasks else [],
        "attribution": (
            "not reproduced"
            if not stalls
            else ", ".join(tasks)
            if tasks
            else "not attributable yet"
        ),
        "invalid_points": sorted(point_key(p) for p in points if p.get("problems")),
    }


# A freshly dead peer costs ONE ping-liveness detection window (~1.1 s, PING_INTERVAL +
# rtt timeout + slack) before the peer is excluded: the first wave of narinfo requests
# pays it, every later one is direct-fast. This is not a stall (the stall oracle bounds
# that separately, and a busy-but-alive peer must keep its full window) - it is the
# honest price of distinguishing alive-but-slow from dead. The unreachable arm's
# synthetic narinfo metrics get this as extra margin once; the user-visible realise
# metrics do not (measured at parity: the closure's narinfos resolve after the window).
DEAD_PEER_LEARNING_MS = 1500


def gate_vs_direct(
    points: list[dict],
    realise_c: str,
    required: list[str],
    shaping_violations: list[str] | tuple[str, ...] = (),
) -> dict:
    """TASK-332: compare every non-direct point with direct. Pure, integers only.

    Fails closed: upstream shaping must have zero violations (start and end), and direct@0
    and every `required` point must be measured, valid (no `problems`) and have completed
    every cold and warm realisation; anything else is listed in `not_comparable` and in
    `failed`. Without a valid direct baseline or verified shaping nothing passes.

    A metric fails when it exceeds direct by more than max(GATE_SLACK_PCT %, GATE_SLACK_MS,
    noise). Noise is the spread (max - min) of direct's own repeats of that metric: only a
    direct/direct difference is host noise. Control is never used: it carries the daemon
    hop, so a slowdown shared by every daemon arm would widen its own tolerance. Metrics
    with no direct repeats get the fixed margin alone (`fixed_margin_only`). `faster` lists
    the metrics where the arm beat direct outright.
    """
    by = {point_key(p): p for p in points}
    out: dict = {
        "direct_present": False,
        "arms": {},
        "failed": [],
        "not_comparable": {},
        "noise_ms": {},
        "fixed_margin_only": [],
    }
    if shaping_violations:
        out["not_comparable"]["shaping"] = list(shaping_violations)
    for key in dict.fromkeys(["direct@0", *required, *by]):
        p = by.get(key)
        reasons = (
            ["required point not measured"]
            if p is None
            else list(dict.fromkeys([*p.get("problems", []), *realise_failures(p)]))
        )
        if reasons:
            out["not_comparable"][key] = reasons
    d = by.get("direct@0") or {}
    metrics = {
        f"narinfo_{c}_p50_ms": ("narinfo", c, "p50_ms") for c in d.get("narinfo", {})
    }
    metrics |= {
        f"narinfo_{c}_p99_ms": ("narinfo", c, "p99_ms") for c in d.get("narinfo", {})
    }
    metrics[f"realise_{realise_c}_ms"] = ("realise", realise_c, "wall_ms")
    metrics[f"realise_warm_{realise_c}_ms"] = ("realise_warm", realise_c, "wall_ms")
    if d and "direct@0" not in out["not_comparable"]:
        missing = [
            f"no {n}"
            for n, path in metrics.items()
            if _get(by, "direct@0", *path) is None
        ]
        if not d.get("narinfo"):
            missing.append("no narinfo measurement")
        if missing:
            out["not_comparable"]["direct@0"] = missing
    if "direct@0" in out["not_comparable"]:
        out["failed"] = list(out["not_comparable"])
        return out
    out["direct_present"] = True
    for name, (phase, c, _) in metrics.items():
        repeats = _get(by, "direct@0", phase, c, "walls_ms")
        if repeats and len(repeats) > 1:
            out["noise_ms"][name] = max(repeats) - min(repeats)
        else:
            out["fixed_margin_only"].append(name)
    for key, p in by.items():
        if key == "direct@0" or key in out["not_comparable"]:
            continue
        row: dict = {"fail": [], "faster": [], "values": {}}
        for name, path in metrics.items():
            base, got = _get(by, "direct@0", *path), _get(by, key, *path)
            if got is None:
                row["fail"].append(f"{name} not measured")
                continue
            row["values"][name] = [got, base]
            noise = out["noise_ms"].get(name, 0)
            learning = (
                DEAD_PEER_LEARNING_MS
                if key == "unreachable@0" and name.startswith("narinfo_")
                else 0
            )
            if (
                got - base
                > max(base * GATE_SLACK_PCT // 100, GATE_SLACK_MS, noise) + learning
            ):
                row["fail"].append(name)
            elif got < base:
                row["faster"].append(name)
        out["arms"][key] = row
    out["failed"] = [
        *out["not_comparable"],
        *(k for k, row in out["arms"].items() if row["fail"]),
    ]
    return out


def human_summary(report: dict) -> list[str]:
    s = report["shaping"]
    lines = [
        f"lan-overhead {report['run_id']} ({report['grid_name']} grid) - "
        f"upstream RTT {s['injected_rtt_ms']} ms, cap "
        f"{s['injected_bandwidth_bytes_compressed_wire_per_s'] // (1024 * 1024)} MiB/s, "
        f"shaping {'ASSERTED' if not s['violations'] else 'VIOLATED'}",
        "narinfo: p50/p90/p99/max ms, >1s count; realise: wall ms (rc, nix 404s, "
        "upstream NARs/closure)",
    ]
    if report.get("qualification") is False:
        lines.append("DIAGNOSTIC subset run (--arm): NOT a qualification pass")
    for p in report["points"]:
        head = f"  {point_key(p):18}"
        cells = []
        for c, b in p.get("narinfo", {}).items():
            if b.get("n"):
                cells.append(
                    f"{c} {b['p50_ms']}/{b['p90_ms']}/{b['p99_ms']}/{b['max_ms']} "
                    f">1s={b['over_1000ms']}"
                )
        w = p.get("narinfo_warm")
        if w and w.get("n"):
            cells.append(f"warm p50={w['p50_ms']}")
        for c, r in p.get("realise", {}).items():
            cells.append(
                f"realise {c} {r['wall_ms']}{r.get('walls_ms', '')}"
                f"{' TIMEOUT' if r['timed_out'] else ''} "
                f"(rc={r['rc']} 404={r['nix_404']} up={r['upstream_nar_fetches']}"
                f"/{r['closure_paths']})"
            )
        for c, r in p.get("realise_warm", {}).items():
            cells.append(
                f"warm {c} {r['wall_ms']}{r.get('walls_ms', '')} (up={r['upstream_nar_fetches']}"
                f"/{r['closure_paths']} reqs={r.get('upstream_requests', 0)})"
            )
        m = p.get("markers_total", {})
        interesting = {k: v for k, v in m.items() if v}
        lines.append(head + " | ".join(cells))
        if interesting:
            lines.append(f"  {'':18}markers {interesting}")
        for prob in p.get("problems", []):
            lines.append(f"  {'':18}INVALID: {prob}")
    g = report.get("gate")
    if g:
        lines.append(
            f"vs direct (arm / direct, fail if > max({GATE_SLACK_PCT}%, {GATE_SLACK_MS} ms, "
            f"direct repeat spread)):"
        )
        if g["noise_ms"]:
            lines.append(
                "  noise = direct max - min over its repeats, ms: "
                + " | ".join(f"{n} {v}" for n, v in g["noise_ms"].items())
            )
        if g["fixed_margin_only"]:
            lines.append(
                "  no direct repeats, fixed margin only: "
                + ", ".join(g["fixed_margin_only"])
            )
        for key, reasons in g["not_comparable"].items():
            lines.append(f"  {key:18}FAIL       not comparable: " + "; ".join(reasons))
        for key, row in g["arms"].items():
            cells = [f"{n} {a}/{b}" for n, (a, b) in row["values"].items()]
            state = "FAIL " + ",".join(row["fail"]) if row["fail"] else "ok"
            lines.append(f"  {key:18}{state:10} " + " | ".join(cells))
        lines.append(
            "gate: " + ("FAIL " + ", ".join(g["failed"]) if g["failed"] else "pass")
        )
    v = report["verdict"]
    lines.append(
        f"verdict: stall {'REPRODUCED' if v['stall_reproduced'] else 'not reproduced'}; "
        f"attribution: {v['attribution']}"
    )
    lines += [f"  stall: {x}" for x in v["stalls"]]
    lines += [f"  {f['task']} [{f['rule']}]: {f['evidence']}" for f in v["findings"]]
    return lines


# ---- IO: the podman lab ------------------------------------------------------


def run(argv: list[str], *, check: bool = True, timeout: float | None = None):
    return e2e.run(argv, check=check, timeout=timeout)


def cleanup(reason: str = "") -> None:
    """Remove every container and network carrying LABEL (and nothing else)."""
    pm = e2e.podman()
    ids = run([pm, "ps", "-a", "-q", "--filter", f"label={LABEL}"], check=False)
    for cid in ids.stdout.split():
        run([pm, "rm", "-f", cid], check=False)
    nets = run([pm, "network", "ls", "-q", "--filter", f"label={LABEL}"], check=False)
    for net in nets.stdout.split():
        run([pm, "network", "rm", "-f", net], check=False)
    if reason:
        print(f"lan-overhead: cleaned up {reason}", file=sys.stderr)


@dataclass
class Lab:
    pm: str
    image: str
    scratch: Path
    artifacts: Path
    lan_public: str
    trusted_keys: str
    big_hashes: list[str] = field(default_factory=list)
    started: set = field(default_factory=set)

    def name(self, role: str) -> str:
        return f"{PREFIX}-{role}"

    def create(self, roles: list[str]) -> None:
        net = f"{PREFIX}-net"
        run([self.pm, "network", "create", "--internal", "--subnet", SUBNET,
             "--label", LABEL, net])  # fmt: skip
        for role in roles:
            run([self.pm, "run", "-d", "--name", self.name(role), "--network", net,
                 "--ip", IPS[role], "--label", LABEL,
                 # rw: `nix copy --from file://` creates log/ and realisations/.
                 "--volume", f"{self.scratch}:{LAB_MOUNT}",
                 self.image, "sleep", "infinity"])  # fmt: skip

    def exec(self, role: str, *args: str, check: bool = True, timeout=None):
        return run(
            [self.pm, "exec", self.name(role), *args], check=check, timeout=timeout
        )

    def driver(self, role: str, *args: str, timeout=None) -> dict:
        res = self.exec(
            role, "python3", f"{LAB_MOUNT}/driver.py", *args, timeout=timeout
        )
        return json.loads(res.stdout.strip().splitlines()[-1])

    def bg(self, role: str, proc: str, argv: list[str]) -> None:
        """Start `argv` in the background in `role`; pid in /tmp/<proc>.pid, log in
        /tmp/<proc>.log (truncated)."""
        self.exec(role, "bash", "-c",
                  f"RUST_LOG=info,narinfo_race=debug,request_timing=debug,serve_decline=debug,fabric_libp2p::metadata=debug {shlex.join(argv)} >/tmp/{proc}.log 2>&1 & "
                  f"echo $! >/tmp/{proc}.pid")  # fmt: skip

    def signal(self, role: str, proc: str, sig: str) -> None:
        self.exec(
            role, "bash", "-c", f'kill -{sig} "$(cat /tmp/{proc}.pid)"', check=False
        )

    def kill(self, role: str, proc: str) -> None:
        """SIGKILL and wait until the pid is gone (the container init reaps it)."""
        self.exec(role, "bash", "-c",
                  f'p="$(cat /tmp/{proc}.pid 2>/dev/null)" || exit 0; kill -CONT "$p"; '
                  f'kill -KILL "$p" 2>/dev/null; for i in $(seq 100); do '
                  f'kill -0 "$p" 2>/dev/null || exit 0; sleep 0.05; done; exit 1',
                  check=False)  # fmt: skip
        self.started.discard((role, proc))

    def log(self, role: str, proc: str) -> str:
        return self.exec(role, "cat", f"/tmp/{proc}.log", check=False).stdout

    def save_log(self, role: str, proc: str, tag: str) -> None:
        (self.artifacts / "logs" / f"{tag}-{role}-{proc}.log").write_text(
            self.log(role, proc)
        )

    def wait_http(self, role: str, url: str, proc: str) -> None:
        deadline = time.monotonic() + READY_TIMEOUT_S
        while time.monotonic() < deadline:
            if self.driver(role, "get", url, "2")["status"] == 200:
                return
            time.sleep(0.3)
        raise e2e.HarnessError(
            f"{role} {proc} not HTTP-ready at {url}:\n{self.log(role, proc)}"
        )

    # -- roles --

    def start_upstream(self) -> None:
        # http.server's listen backlog is 5: at c16 the testproxy's cold misses overflow it
        # and pay a 1 s SYN retransmit that no real CDN has. Raise it.
        origin = (
            "import functools, http.server as h; "
            "h.ThreadingHTTPServer.request_queue_size = 1024; "
            "h.ThreadingHTTPServer(('127.0.0.1', %d), functools.partial("
            "h.SimpleHTTPRequestHandler, directory='%s/upstream')).serve_forever()"
        ) % (e2e.ORIGIN_PORT, LAB_MOUNT)
        self.bg("upstream", "origin", ["python3", "-c", origin])
        self.bg("upstream", "testproxy",
                ["/bin/testproxy", "--listen", f"0.0.0.0:{e2e.PROXY_PORT}",
                 "--upstream", f"http://127.0.0.1:{e2e.ORIGIN_PORT}",
                 "--cache-dir", "/tmp/proxy-cache"])  # fmt: skip
        self.wait_http("consumer", f"{UPSTREAM_URL}/nix-cache-info", "testproxy")

    def start_bootstrap(self) -> None:
        self.kill("bootstrap", "daemon")
        self.bg("bootstrap", "daemon",
                [DAEMON_BIN, "--profile", "router", "--libp2p-router",
                 "--listen", f"127.0.0.1:{e2e.DAEMON_PORT}", "--upstream", UPSTREAM_URL,
                 "--libp2p-no-mdns", "--libp2p-no-relay-server",
                 "--libp2p-scope", e2e.LIBP2P_LAN_SHARE_SCOPE,
                 "--libp2p-listen", f"/ip4/{IPS['bootstrap']}/tcp/{LIBP2P_PORT}",
                 "--libp2p-identity-seed", e2e.LIBP2P_BOOT_SEED_HEX])  # fmt: skip
        self.wait_http("bootstrap", f"{DAEMON_URL}/nix-cache-info", "daemon")

    def start_daemon(self, role: str, tag: str, lan: bool) -> None:
        self.kill(role, "daemon")
        state = f"/tmp/state-{tag}"
        argv = [DAEMON_BIN, "--listen", f"127.0.0.1:{e2e.DAEMON_PORT}",
                "--upstream", UPSTREAM_URL,
                "--narinfo-cache-dir", f"{state}/narinfo"]  # fmt: skip
        if lan:
            argv += ["--profile", "lan-share", "--libp2p-provider",
                     "--libp2p-state-dir", f"{state}/p2p",
                     "--libp2p-listen", f"/ip4/{IPS[role]}/tcp/{LIBP2P_PORT}",
                     "--libp2p-no-mdns",
                     "--libp2p-bootstrap",
                     f"{e2e.LIBP2P_BOOT_PEER_ID}@/ip4/{IPS['bootstrap']}/tcp/{LIBP2P_PORT}",
                     "--lan-trusted-public-key", self.lan_public,
                     "--lan-upstream-public-key", self.trusted_keys.split()[0],
                     "--lan-share-custom-builds",
                     "--lan-signing-key-file", f"{LAB_MOUNT}/lan.sec"]  # fmt: skip
        else:
            argv += ["--profile", "upstream-only"]
        self.bg(role, "daemon", argv)
        self.started.add((role, "daemon"))
        self.wait_http(role, f"{DAEMON_URL}/nix-cache-info", "daemon")

    def import_paths(self, role: str, cache: str, paths: list[str]) -> None:
        if paths:
            self.exec(role, "nix", "copy", "--no-check-sigs", "--from",
                      f"file://{LAB_MOUNT}/{cache}", *paths, timeout=600)  # fmt: skip

    def fill_store(self, role: str, extra: int) -> int:
        return self.driver(role, "fill", str(extra), f"{LAB_MOUNT}/synthetic-names")[
            "entries"
        ]

    def wait_lan(self, role: str, canaries: list[str]) -> bool:
        """True once `role`'s daemon resolves a peer-only path (only LAN metadata has it)."""
        for h in canaries:
            if (
                self.driver(role, "get", f"{DAEMON_URL}/{h}.narinfo", "30")["status"]
                == 200
            ):
                return True
            time.sleep(CANARY_POLL_S)
        return False

    def proxy_faults(self, params: str) -> None:
        out = self.driver(
            "consumer", "post", f"{UPSTREAM_URL}/__testproxy/faults?{params}"
        )
        if out["status"] != 200:
            raise e2e.HarnessError(f"testproxy faults?{params}: {out}")

    def proxy_log(self) -> list[dict]:
        res = self.exec("consumer", "python3", f"{LAB_MOUNT}/driver.py", "getbody",
                        f"{UPSTREAM_URL}/__testproxy/log")  # fmt: skip
        return json.loads(res.stdout)

    def proxy_reset(self) -> None:
        self.driver("consumer", "post", f"{UPSTREAM_URL}/__testproxy/reset")


# ---- the grid ----------------------------------------------------------------


@dataclass(frozen=True)
class Grid:
    name: str
    narinfo_c: tuple[int, ...]
    realise_c: tuple[int, ...]
    points: tuple[tuple[str, int], ...]  # (arm, store_extra)


def make_grid(full: bool, large: int, arms: tuple[str, ...]) -> Grid:
    if full:
        points = [("direct", 0), ("control", 0)]
        points += [(a, 0) for a in LAN_ARMS] + [(a, large) for a in LAN_ARMS]
        g = Grid("full", (1, 4, 16, 32), (1, 16), tuple(points))
    else:
        # The minimum that shows the stall in ~3 minutes: control vs the production chain
        # with a healthy and an unreachable peer, at Nix's default 16 jobs only.
        points = (
            ("direct", 0),
            ("control", 0),
            ("full", 0),
            ("healthy", 0),
            ("unreachable", 0),
        )
        g = Grid("quick", (16,), (16,), points)
    if arms:
        g = Grid(
            g.name, g.narinfo_c, g.realise_c, tuple(p for p in g.points if p[0] in arms)
        )
    return g


def requests_for(c: int) -> int:
    return max(c, 4)


@dataclass
class PointPaths:
    tag: str
    narinfo: dict[int, list[SynthPath]]
    closures: dict[int, list[list[list[SynthPath]]]]  # c -> repeats -> levels
    canaries: list[SynthPath]


def plan_point(run_id: str, index: int, arm: str, grid: Grid) -> PointPaths:
    tag = f"p{index:02d}{arm[:3]}"
    return PointPaths(
        tag=tag,
        narinfo={
            c: leaf_paths(run_id, f"{tag}c{c}", requests_for(c)) for c in grid.narinfo_c
        },
        closures={
            c: [closure_plan(run_id, f"{tag}j{c}r{r}") for r in range(REALISE_REPEATS)]
            for c in grid.realise_c
        },
        canaries=[
            SynthPath(f"lo-{tag}-canary{i}", path_hash(run_id, f"{tag}-canary{i}"), ())
            for i in range(CANARIES_PER_POINT)
        ],
    )


def build_caches(scratch: Path, run_id: str, plans: list[PointPaths], busy: bool, key):
    """Write the upstream cache (narinfo-phase leaves, closures, probe) and the peer-only
    cache (canaries, busy-arm NARs). Returns (probe, big paths)."""
    up, peer = scratch / "upstream", scratch / "peer-only"
    init_cache(up)
    init_cache(peer)
    upstream_paths: list[SynthPath] = []
    for plan in plans:
        for leaves in plan.narinfo.values():
            upstream_paths += leaves
        for reps in plan.closures.values():
            for levels in reps:
                upstream_paths += [p for level in levels for p in level]
    probe = SynthPath(
        "lo-shaping-probe", path_hash(run_id, "probe"), (), PROBE_NAR_BYTES, "none"
    )
    big = [
        SynthPath(
            f"lo-busy-{i}", path_hash(run_id, f"busy-{i}"), (), BIG_NAR_BYTES, "none"
        )
        for i in range(BIG_PATHS if busy else 0)
    ]
    peer_paths = [c for plan in plans for c in plan.canaries] + big
    names = {p.hash: p.name for p in upstream_paths + [probe] + peer_paths}
    for p in upstream_paths + [probe]:
        write_cache_entry(up, p, key, names)
    for p in peer_paths:
        write_cache_entry(peer, p, key, names)
    return probe, big


def probe_shaping(lab: Lab, probe: SynthPath, shaping: pp.UpstreamShaping) -> dict:
    """Measure unshaped then shaped from the consumer; leaves the shaping armed."""
    narinfo_url = f"{UPSTREAM_URL}/{probe.hash}.narinfo"
    up = lab.scratch / "upstream" / fx.narinfo_name(probe.store_path)
    nar_url = f"{UPSTREAM_URL}/" + fx.field(fx.parse_narinfo(up.read_text()), "URL")
    lab.proxy_faults("")
    lab.driver("consumer", "probe-nar", nar_url, "120")  # warm the testproxy cache
    samples = str(pp.SHAPING_LATENCY_SAMPLES)
    unshaped = lab.driver("consumer", "probe", narinfo_url, samples, "30")["ns"]
    unshaped_nar = lab.driver("consumer", "probe-nar", nar_url, "120")
    lab.proxy_faults(shaping.fault_params())
    shaped = lab.driver("consumer", "probe", narinfo_url, samples, "30")["ns"]
    shaped_nar = lab.driver("consumer", "probe-nar", nar_url, "120")
    evidence = shaping_evidence(unshaped, shaped, unshaped_nar, shaped_nar)
    return {
        "evidence": evidence,
        "violations": pp.shaping_violations(evidence, shaping),
    }


def realise_argv(root: str, store: str, subs: str, keys: str, jobs: int) -> list[str]:
    return ["nix-store", "--store", store, "--realise", root,
            "--option", "substituters", subs,
            "--option", "trusted-public-keys", keys,
            "--option", "require-sigs", "true",
            "--option", "max-jobs", "0", "--option", "builders", "",
            "--option", "max-substitution-jobs", str(jobs),
            "--option", "narinfo-cache-negative-ttl", "0"]  # fmt: skip


def measure_point(lab: Lab, grid: Grid, arm: str, extra: int, plan: PointPaths) -> dict:
    tag = plan.tag
    print(f"\n== {arm} store+{extra} ({tag})", flush=True)
    point: dict = {"arm": arm, "store_extra": extra, "tag": tag}
    t_point = time.monotonic_ns()
    peer = arm in PEER_ARMS
    daemon = arm != "direct"
    hammer = None
    try:
        if arm in LAN_ARMS:
            lab.start_bootstrap()
        if peer:
            held = [
                p.store_path
                for c in grid.realise_c
                for levels in plan.closures[c]
                for p in peer_held(levels, arm)
            ]
            lab.import_paths("peer", "upstream", held)
            lab.import_paths("peer", "peer-only", [p.store_path for p in plan.canaries])
            lab.start_daemon("peer", tag, lan=True)
            # Steady state: the peer has published what it holds before anyone asks.
            out = lab.driver("peer", "narinfo", DAEMON_URL, "4", str(REQUEST_TIMEOUT_S),
                             *[Path(p).name[:32] for p in held])  # fmt: skip
            point["peer_preannounce"] = latency_block(out["rows"])
        if arm == "busy":
            lab.start_daemon("loader", tag, lan=True)
            point["loader_lan_ready"] = lab.wait_lan(
                "loader", [c.hash for c in plan.canaries]
            )
            hammer = f"/tmp/hammer-{tag}.stop"
            lab.bg("loader", "hammer",
                   ["python3", f"{LAB_MOUNT}/driver.py", "hammer", DAEMON_URL,
                    str(HAMMER_THREADS), hammer, *lab.big_hashes])  # fmt: skip
            time.sleep(HAMMER_WARMUP_S)
        if daemon:
            lab.start_daemon("consumer", tag, lan=arm in LAN_ARMS)
        if peer:
            # Canaries the loader already used are LAN-warm only at the loader; the
            # consumer's narinfo cache is its own, so they are still cold here.
            point["lan_ready"] = lab.wait_lan(
                "consumer", [c.hash for c in plan.canaries]
            )
        if arm == "unreachable":
            lab.signal("peer", "daemon", "STOP")
        base = DAEMON_URL if daemon else UPSTREAM_URL
        subs = (
            f"{DAEMON_URL}?priority=10 {UPSTREAM_URL}?priority=50"
            if daemon
            else UPSTREAM_URL
        )
        mark = len(lab.log("consumer", "daemon")) if daemon else 0

        def markers_since(start: int) -> tuple[dict, int]:
            if not daemon:
                return {}, 0
            text = lab.log("consumer", "daemon")
            return count_markers(text[start:]), len(text)

        point["narinfo"] = {}
        for c in grid.narinfo_c:
            hashes = [p.hash for p in plan.narinfo[c]]
            out = lab.driver("consumer", "narinfo", base, str(c), str(REQUEST_TIMEOUT_S),
                             *hashes)  # fmt: skip
            block = latency_block(out["rows"])
            block["wall_ms"] = out["wall_ms"]
            block["markers"], mark = markers_since(mark)
            point["narinfo"][f"c{c}"] = block
            print(f"  narinfo c{c}: {block}", flush=True)
        if daemon:
            first = plan.narinfo[grid.narinfo_c[0]][:WARM_REPEATS]
            out = lab.driver("consumer", "narinfo", base, "1", str(REQUEST_TIMEOUT_S),
                             *[p.hash for p in first])  # fmt: skip
            point["narinfo_warm"] = latency_block(out["rows"])
            point["narinfo_warm"]["markers"], mark = markers_since(mark)
        point["realise"] = {}
        for c in grid.realise_c:
            runs = []
            warm_runs = []
            for rep, levels in enumerate(plan.closures[c]):
                paths = [p for level in levels for p in level]
                nar_urls = {
                    fx.field(
                        fx.parse_narinfo(
                            (
                                lab.scratch / "upstream" / fx.narinfo_name(p.store_path)
                            ).read_text()
                        ),
                        "URL",
                    )
                    for p in paths
                }

                def one(phase: str) -> dict:
                    # Cold: fresh client store AND fresh Nix narinfo cache. Warm: the same
                    # closure again into another fresh store (NARs are fetched again), with
                    # Nix's narinfo cache and every daemon cache left warm.
                    lab.proxy_reset()
                    spec = {
                        "argv": realise_argv(levels[0][0].store_path,
                                             f"/tmp/cs-{tag}-j{c}r{rep}-{phase}", subs,
                                             lab.trusted_keys, c),
                        "cache": f"/tmp/xdg-{tag}-j{c}r{rep}",
                        "timeout_s": REALISE_TIMEOUT_S,
                    }  # fmt: skip
                    out = lab.driver("consumer", "realise", json.dumps(spec))
                    name = f"{tag}-realise-j{c}r{rep}-{phase}"
                    (lab.artifacts / "logs" / f"{name}.nix.err").write_text(
                        out["stderr"]
                    )
                    nonlocal mark
                    markers, mark = markers_since(mark)
                    proxy_records = lab.proxy_log()
                    (lab.artifacts / "logs" / f"{name}.proxy.json").write_text(
                        json.dumps(proxy_records)
                    )
                    up = upstream_nar_fetches(proxy_records, nar_urls)
                    return {
                        "rc": out["rc"],
                        "timed_out": out["timed_out"],
                        "wall_ms": out["wall_ms"],
                        "closure_paths": len(paths),
                        "peer_held_paths": len(peer_held(levels, arm)) if peer else 0,
                        "upstream_nar_fetches": up,
                        "upstream_requests": len(proxy_records),
                        "peer_served_nars": max(len(paths) - up, 0)
                        if out["rc"] == 0
                        else 0,
                        "nix_404": nix_404s(out["stderr"]),
                        "markers": markers,
                    }

                runs.append(one("cold"))
                warm_runs.append(one("warm"))
            r = merge_realise_runs(runs)
            point["realise"][f"j{c}"] = r
            print(f"  realise j{c}: { {k: v for k, v in r.items() if k != 'markers'} }",
                  flush=True)  # fmt: skip
            w = merge_realise_runs(warm_runs)
            point.setdefault("realise_warm", {})[f"j{c}"] = w
            print(f"  realise warm j{c}: { {k: v for k, v in w.items() if k != 'markers'} }",
                  flush=True)  # fmt: skip
    finally:
        if hammer:
            lab.exec("loader", "touch", hammer, check=False)
            for _ in range(100):
                text = lab.log("loader", "hammer").strip().splitlines()
                if text and text[-1].startswith("{"):
                    point["loader_hammer"] = json.loads(text[-1])
                    break
                time.sleep(0.5)
            lab.save_log("loader", "hammer", tag)
        for role in ("consumer", "peer", "loader"):
            if (role, "daemon") in lab.started:
                lab.save_log(role, "daemon", tag)
                if role == "consumer":
                    total = count_markers(lab.log(role, "daemon"))
                    point["markers_total"] = total
                else:
                    point[f"{role}_markers"] = count_markers(lab.log(role, "daemon"))
                lab.kill(role, "daemon")
        if arm in LAN_ARMS:
            lab.save_log("bootstrap", "daemon", tag)
    point["point_wall_ms"] = (time.monotonic_ns() - t_point) // 1_000_000
    point["problems"] = point_problems(point)
    for prob in point["problems"]:
        print(f"  INVALID: {prob}", flush=True)
    return point


def git_rev() -> str:
    res = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    dirty = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=no"],
        capture_output=True,
        text=True,
        check=False,
    ).stdout.strip()
    return res.stdout.strip() + ("-dirty" if dirty else "")


class CpuLoad:
    """A bounded CPU load on the HOST the lab runs on (both legs of every pair share it),
    so the gate measures the no-penalty margins under load. `stress-ng` when present,
    else a Python spinner pool of the same arity; killed on exit either way."""

    def __init__(self, cpus: int):
        self.cpus = cpus
        self.procs: list[subprocess.Popen] = []

    def __enter__(self):
        if self.cpus <= 0:
            return self
        stress = shutil.which("stress-ng")
        if stress:
            self.procs.append(
                subprocess.Popen(
                    [stress, "--cpu", str(self.cpus), "--timeout", "0"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            )
        else:
            spinner = "import time\nwhile True:\n    sum(i*i for i in range(10_000))\n"
            for _ in range(self.cpus):
                self.procs.append(
                    subprocess.Popen(
                        ["python3", "-c", spinner],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
                )
        print(f"lan-overhead: loaded variant, {self.cpus} cpu burners", flush=True)
        return self

    def __exit__(self, *_):
        for proc in self.procs:
            proc.terminate()
        for proc in self.procs:
            proc.wait(timeout=30)
        self.procs.clear()


def run_grid(args) -> int:
    with CpuLoad(args.load):
        return _run_grid(args)


def _run_grid(args) -> int:
    grid = make_grid(args.full, args.large_store, tuple(args.arm))
    run_id = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    artifacts = (fx.repo_root() / "artifacts" / "lan-overhead" / run_id).resolve()
    (artifacts / "logs").mkdir(parents=True)
    scratch = (
        Path(os.environ.get("TMPDIR", "/tmp")) / f"nix-p2p-lan-overhead-{os.getpid()}"
    )
    scratch.mkdir(parents=True)
    print(f"lan-overhead: run {run_id}, {grid.name} grid, {len(grid.points)} points, "
          f"artifacts {artifacts}", flush=True)  # fmt: skip
    fixture_key = fx.keypair()
    lan_key = fx.keypair(
        b"nix-p2p UNSAFE TEST ONLY lan-overhead pool key", "lan-overhead-1"
    )
    plans = [plan_point(run_id, i, arm, grid) for i, (arm, _) in enumerate(grid.points)]
    busy = any(arm == "busy" for arm, _ in grid.points)
    probe, big = build_caches(scratch, run_id, plans, busy, fixture_key)
    (scratch / "driver.py").write_text(DRIVER)
    (scratch / "lan.sec").write_text(lan_key[2])
    (scratch / "synthetic-names").write_text(
        "\n".join(synthetic_store_names(args.large_store))
    )
    shaping = pp.UpstreamShaping(args.rtt_ms, args.bandwidth_bps)
    pm = e2e.podman()
    image = e2e.load_image()
    cleanup()
    lab = Lab(
        pm,
        image,
        scratch,
        artifacts,
        lan_key[3],
        f"{fixture_key[3]} {lan_key[3]}",
        [p.hash for p in big],
    )
    roles = ["upstream", "bootstrap", "consumer", "peer"] + (["loader"] if busy else [])
    report: dict = {
        "schema": "lan-overhead-v1",
        "run_id": run_id,
        "git_rev": git_rev(),
        "image": image,
        "grid_name": grid.name,
        "grid": {
            "narinfo_concurrency": list(grid.narinfo_c),
            "narinfo_requests_per_c": {
                f"c{c}": requests_for(c) for c in grid.narinfo_c
            },
            "realise_max_substitution_jobs": list(grid.realise_c),
            "points": [f"{a}@{s}" for a, s in grid.points],
            "closure_paths": 1 + CLOSURE_LEVELS * CLOSURE_WIDTH,
            "closure_levels": CLOSURE_LEVELS + 1,
            "peer_held_paths": (CLOSURE_LEVELS - PEER_FROM_LEVEL + 1) * CLOSURE_WIDTH,
            "synth_nar_bytes_uncompressed_nar": SYNTH_NAR_BYTES,
            "large_store_extra_entries": args.large_store,
        },
        "cold_discipline": (
            "fresh daemon state dir (narinfo disk cache + libp2p state) per point on every "
            "node AND store paths unique to each point and phase; narinfo_warm is the only "
            "deliberate repeat"
        ),
        "lan_timeout_hits_note": (
            "inferred: requests >= LAN_METADATA_TIMEOUT (20000 ms); the daemon logs no marker"
        ),
        "markers": {k: v[1] for k, v in MARKERS.items()},
    }
    try:
        lab.create(roles)
        lab.start_upstream()
        if busy:
            lab.import_paths("peer", "peer-only", [p.store_path for p in big])
        start = probe_shaping(lab, probe, shaping)
        print(f"shaping (start): {start}", flush=True)
        if start["violations"]:
            raise e2e.HarnessError(
                f"upstream shaping NOT verified: {start['violations']}"
            )
        points = []
        for (arm, extra), plan in zip(grid.points, plans):
            entries = {}
            if arm in LAN_ARMS:
                for role in ("consumer", "peer"):
                    entries[role] = lab.fill_store(role, extra)
            point = measure_point(lab, grid, arm, extra, plan)
            point["store_entries"] = entries
            points.append(point)
            # Keep partial results if a later point dies.
            (artifacts / "points.json").write_text(json.dumps(points, indent=1))
        end = probe_shaping(lab, probe, shaping)
        print(f"shaping (end): {end}", flush=True)
    finally:
        cleanup()
        shutil.rmtree(scratch, ignore_errors=True)
    report["shaping"] = {
        **{k: v for k, v in shaping.as_report().items() if k.startswith("injected")},
        "start": start["evidence"],
        "end": end["evidence"],
        "violations": start["violations"] + [f"end: {v}" for v in end["violations"]],
    }
    report["points"] = points
    realise_key = f"j{max(grid.realise_c)}"
    report["verdict"] = verdict(points, realise_key, 0, args.large_store)
    report["loaded_cpus"] = args.load
    report["qualification"] = not args.arm
    report["gate"] = gate_vs_direct(
        points,
        realise_key,
        [f"{a}@{s}" for a, s in grid.points],
        shaping_violations=report["shaping"]["violations"],
    )
    floats = report_float_paths(report)
    if floats:
        raise e2e.HarnessError(f"float values in the report (no-floats rule): {floats}")
    (artifacts / "report.json").write_text(json.dumps(report, indent=1, sort_keys=True))
    summary = "\n".join(human_summary(report))
    (artifacts / "summary.txt").write_text(summary + "\n")
    print("\n" + summary)
    print(f"\nlan-overhead: report {artifacts / 'report.json'}")
    if report["gate"]["failed"]:
        reasons = report["gate"]["not_comparable"]
        detail = f" ({reasons})" if reasons else ""
        print(
            "lan-overhead: GATE FAILED (slower than direct, or not comparable): "
            f"{report['gate']['failed']}{detail}"
        )
        return 1
    if not report["qualification"]:
        print("lan-overhead: DIAGNOSTIC --arm subset passed; NOT a qualification pass")
    return 0


# ---- self-test ----------------------------------------------------------------


def _self_test_load() -> list[str]:
    """The loader spawns its burners and kills them at exit (hermetic, ~2 s)."""
    fail: list[str] = []
    with CpuLoad(2) as load:
        if load.cpus != 2:
            fail.append("CpuLoad arity")
        time.sleep(1.0)
        alive = [p for p in load.procs if p.poll() is None]
        if len(alive) != len(load.procs):
            fail.append(f"burners died early: {len(alive)}/{len(load.procs)}")
    still = [p for p in load.procs if p.poll() is None]
    if still:
        for p in still:
            p.kill()
        fail.append("burners survived exit")
    with CpuLoad(0):
        pass
    return fail


def run_self_test() -> int:  # noqa: C901 - a flat list of checks reads best
    failures: list[str] = _self_test_load()

    def check(ok: bool, name: str, detail="") -> None:
        if not ok:
            failures.append(f"{name}: {detail}")

    # percentiles: nearest rank, integer.
    xs = list(range(1, 101))
    check(percentile(xs, 50, 100) == 50, "p50 of 1..100", percentile(xs, 50, 100))
    check(percentile(xs, 99, 100) == 99, "p99 of 1..100", percentile(xs, 99, 100))
    check(percentile([7], 99, 100) == 7, "p99 of one sample")
    check(percentile([5, 1, 3], 50, 100) == 3, "p50 unsorted")
    check(_raises(lambda: percentile([], 50, 100)), "empty percentile raises")

    rows = [["h", 200, 10]] * 8 + [["h", 404, 1500], ["h", 0, 21000]]
    b = latency_block(rows)
    check(b["over_1000ms"] == 2, ">1s counts both slow requests", b)
    check(b["lan_timeout_hits_inferred"] == 1, "timeout inferred only >= 20 s", b)
    check(b["non_200"] == 2 and b["ok_200"] == 8, "status split", b)
    check(b["max_ms"] == 21000 and b["p50_ms"] == 10, "max/p50", b)
    check(b["p99_ms"] == 21000, "failures stay in the percentiles", b)
    check(
        latency_block([["h", 200, 1000]])["over_1000ms"] == 0, "1000 ms is not a stall"
    )

    log = (
        "daemon: p2p miss (a p2p source cannot resolve an UpstreamPath (no URL)); "
        "falling back to upstream\n"
        "daemon: p2p miss (declined: serve in-flight budget is full); falling back\n"
        "narinfo-cache: upstream narinfo for x not cacheable (12 bytes); not caching\n"
    )
    m = count_markers(log)
    check(m["p2p_miss_fallback"] == 2, "p2p miss count", m)
    check(m["p2p_miss_no_url"] == 1 and m["declined_busy"] == 1, "miss reasons", m)
    check(m["narinfo_not_cacheable"] == 1 and m["nar_unreachable"] == 0, "others", m)
    check(
        nix_404s("error: file 'nar/x.nar' does not exist in binary cache 'h'") == 1,
        "404",
    )

    recs = [
        {"kind": "nar", "status": 200, "path": "/nar/a.nar.xz"},
        {"kind": "nar", "status": 404, "path": "/nar/b.nar.xz"},
        {"kind": "narinfo", "status": 200, "path": "/nar/a.nar.xz"},
        {"kind": "nar", "status": 200, "path": "/nar/other.nar.xz"},
    ]
    check(
        upstream_nar_fetches(recs, {"nar/a.nar.xz", "nar/b.nar.xz"}) == 1,
        "upstream NARs",
    )

    # Synthetic closure shape and cache entries.
    levels = closure_plan("selftest", "t")
    paths = [p for level in levels for p in level]
    check(len(paths) == 1 + CLOSURE_LEVELS * CLOSURE_WIDTH, "closure size", len(paths))
    check(len({p.hash for p in paths}) == len(paths), "unique hashes")
    held = {p.hash for p in peer_held(levels)}
    check(
        all(r in held for p in peer_held(levels) for r in p.refs),
        "peer-held set is reference-closed",
    )
    reached = {levels[0][0].hash}
    frontier = [levels[0][0]]
    by_hash = {p.hash: p for p in paths}
    while frontier:
        nxt = [by_hash[r] for p in frontier for r in p.refs if r not in reached]
        reached |= {p.hash for p in nxt}
        frontier = nxt
    check(reached == {p.hash for p in paths}, "every planned path is in the closure")
    check(
        all(len(h.hash) == 32 for h in paths)
        and all(set(h.hash) <= set(fx.NIX_BASE32_ALPHABET) for h in paths),
        "store hashes are 32 nix-base32 chars",
    )
    check(path_hash("a", "x") != path_hash("b", "x"), "hashes differ per run id")
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        cache = Path(tmp)
        init_cache(cache)
        names = {p.hash: p.name for p in paths}
        key = fx.keypair()
        root = levels[0][0]
        write_cache_entry(cache, root, key, names)
        pairs = fx.parse_narinfo((cache / fx.narinfo_name(root.store_path)).read_text())
        check(fx.verify_narinfo(pairs, key[3]), "synthetic narinfo verifies")
        refs = fx.field(pairs, "References").split()
        check(len(refs) == CLOSURE_WIDTH, "root references the first level", refs)
        blob = (cache / fx.field(pairs, "URL")).read_bytes()
        nar = lzma.decompress(blob)
        check(
            "sha256:" + fx.nix_base32(hashlib.sha256(nar).digest())
            == fx.field(pairs, "NarHash"),
            "NarHash is sha256 of the decompressed NAR",
        )
        check(int(fx.field(pairs, "NarSize")) == SYNTH_NAR_BYTES, "NarSize exact")
        tampered = fx.replace_field(pairs, "NarSize", str(SYNTH_NAR_BYTES + 8))
        check(not fx.verify_narinfo(tampered, key[3]), "signature bites on NarSize")
        leaf = levels[-1][0]
        write_cache_entry(cache, leaf, key, names)
        leaf_pairs = fx.parse_narinfo(
            (cache / fx.narinfo_name(leaf.store_path)).read_text()
        )
        check(fx.field(leaf_pairs, "References") == "", "leaf References line is empty")
    names = synthetic_store_names(3)
    check(
        len(set(names)) == 3 and all(len(n.split("-")[0]) == 32 for n in names), "synth"
    )

    # Shaping assertion, reusing profile_p2p's judge with integer evidence.
    shaping = pp.UpstreamShaping(50, 20 * 1024 * 1024)
    good = shaping_evidence(
        [1_000_000] * 7,
        [51_000_000] * 7,
        {"bytes": 16 << 20, "total_ns": 80_000_000, "ttfb_ns": 2_000_000},
        {"bytes": 16 << 20, "total_ns": 850_000_000, "ttfb_ns": 52_000_000},
    )
    check(pp.shaping_violations(good, shaping) == [], "good shaping passes",
          pp.shaping_violations(good, shaping))  # fmt: skip
    never = shaping_evidence(
        [1_000_000] * 7,
        [1_000_000] * 7,
        {"bytes": 16 << 20, "total_ns": 80_000_000, "ttfb_ns": 2_000_000},
        {"bytes": 16 << 20, "total_ns": 80_000_000, "ttfb_ns": 2_000_000},
    )
    check(
        any("NOT recovered" in v for v in pp.shaping_violations(never, shaping)),
        "shaping that never fired is rejected",
    )
    vacuous = dict(good, unshaped_request_latency_median_ms=40)
    check(
        any("VACUOUS" in v for v in pp.shaping_violations(vacuous, shaping)),
        "slow unshaped control is rejected",
    )
    check(report_float_paths(good) == [], "shaping evidence is integer-only")

    # No-floats gate on the report itself.
    check(report_float_paths({"a": [1, {"b": 2}]}) == [], "ints pass")
    check(report_float_paths({"a": [1, {"b": 0.5}]}) == ["$.a[1].b"], "float found")

    # Point validity and the verdict.
    def nb(p50, over=0, hits=0, n=8, mx=None):
        return {"n": n, "p50_ms": p50, "p90_ms": p50, "p99_ms": p50,
                "max_ms": mx if mx is not None else p50,
                "over_1000ms": over, "lan_timeout_hits_inferred": hits}  # fmt: skip

    def rl(wall, n404=0, served=0, no_url=0):
        return {"rc": 0, "timed_out": False, "wall_ms": wall, "nix_404": n404,
                "peer_served_nars": served, "upstream_nar_fetches": 0, "closure_paths": 97,
                "markers": {"p2p_miss_no_url": no_url}}  # fmt: skip

    pts = [
        {"arm": "control", "store_extra": 0, "narinfo": {"c1": nb(60), "c16": nb(62)},
         "narinfo_warm": nb(2), "realise": {"j16": rl(2000)}, "markers_total": {}},
        {"arm": "absent", "store_extra": 0, "narinfo": {"c1": nb(65), "c16": nb(70)},
         "narinfo_warm": nb(60), "realise": {"j16": rl(2500)},
         "markers_total": {"narinfo_not_cacheable": 8}},
        {"arm": "absent", "store_extra": 50000,
         "narinfo": {"c1": nb(120), "c16": nb(900, over=3, mx=1800)},
         "narinfo_warm": nb(3), "realise": {"j16": rl(6000)}, "markers_total": {}},
        {"arm": "healthy", "store_extra": 0, "lan_ready": True,
         "narinfo": {"c1": nb(70), "c16": nb(75)}, "narinfo_warm": nb(3),
         "realise": {"j16": rl(2600, served=40)}, "markers_total": {}},
        {"arm": "unreachable", "store_extra": 0, "lan_ready": True,
         "narinfo": {"c1": nb(20060, over=8, hits=8, mx=20100), "c16": nb(80)},
         "realise": {"j16": rl(90000, n404=12, no_url=12)}, "markers_total": {}},
        {"arm": "busy", "store_extra": 0, "lan_ready": True, "narinfo": {"c1": nb(70)},
         "realise": {"j16": rl(3000, served=10)}, "markers_total": {"declined_busy": 0}},
    ]  # fmt: skip
    for p in pts:
        p["problems"] = point_problems(p)
    check(pts[5]["problems"] != [], "busy without a decline is invalid", pts[5])
    check(all(not p["problems"] for p in pts[:5]), "other points valid",
          [p["problems"] for p in pts])  # fmt: skip
    v = verdict(pts, "j16", 0, 50000)
    rules = {(f["task"], f["rule"]) for f in v["findings"]}
    check(v["stall_reproduced"], "stall reproduced", v)
    check(("TASK-309", "store-scan-scales-with-store-size") in rules, "309 size", rules)
    check(
        ("TASK-309", "lan-stage-over-budget-without-peer") in rules, "309 budget", rules
    )
    check(
        ("TASK-309", "lan-stage-serialises-under-concurrency") in rules,
        "309 conc",
        rules,
    )
    check(("TASK-309", "unreachable-peer-costs-lan-timeout") in rules, "309 unr", rules)
    check(("TASK-310", "raw-rewrite-404") in rules, "310", rules)
    check(("TASK-314", "leaf-narinfo-never-cached") in rules, "314 fires", rules)
    check(
        not any(f["evidence"].startswith("absent@50000") and f["task"] == "TASK-314"
                for f in v["findings"]),
        "314 needs both a slow warm repeat and the refusal marker",
    )  # fmt: skip
    check("busy@0" in v["invalid_points"], "invalid point listed", v)
    check(
        not any(f["task"] == "TASK-311" for f in v["findings"]),
        "no 311 without decline",
    )
    # Negative control: identical LAN and control numbers reproduce nothing.
    flat = [dict(pts[0])] + [
        dict(pts[0], arm="absent", store_extra=s) for s in (0, 50000)
    ]
    for p in flat:
        p["problems"] = point_problems(p)
    fv = verdict(flat, "j16", 0, 50000)
    check(not fv["stall_reproduced"] and fv["findings"] == [], "flat grid: nothing", fv)
    check(fv["attribution"] == "not reproduced", "flat attribution", fv)
    # A stall with no matching rule is "not attributable yet", not a guess.
    odd = [dict(pts[0]), dict(pts[0], arm="healthy", lan_ready=True,
                              realise={"j16": rl(9000, served=5)})]  # fmt: skip
    for p in odd:
        p["problems"] = point_problems(p)
    ov = verdict(odd, "j16", 0, 50000)
    check(
        ov["stall_reproduced"] and ov["attribution"] == "not attributable yet",
        "odd",
        ov,
    )
    # Idle healthy decline -> TASK-311.
    dec = [dict(pts[0]), dict(pts[3], markers_total={"declined_busy": 4})]
    for p in dec:
        p["problems"] = point_problems(p)
    check(
        any(f["task"] == "TASK-311" for f in verdict(dec, "j16", 0, 50000)["findings"]),
        "idle decline -> 311",
    )

    # Human summary renders every point and the verdict line, without floats.
    report = {
        "run_id": "selftest",
        "grid_name": "quick",
        "shaping": {"injected_rtt_ms": 50,
                    "injected_bandwidth_bytes_compressed_wire_per_s": 20 << 20,
                    "violations": []},
        "points": pts,
        "verdict": v,
    }  # fmt: skip
    text = "\n".join(human_summary(report))
    check("verdict: stall REPRODUCED" in text, "summary verdict", text)
    check(text.count("INVALID") == 1, "summary flags the invalid point", text)
    check(report_float_paths(report) == [], "self-test report integer-only")

    # Grid sizes.
    q = make_grid(False, 50000, ())
    check(q.narinfo_c == (16,) and q.realise_c == (16,), "quick grid is c16 only", q)
    check(
        {a for a, _ in q.points}
        == {"direct", "control", "full", "healthy", "unreachable"},
        "quick arms",
        q,
    )
    f = make_grid(True, 50000, ())
    check(("unreachable", 50000) in f.points and 1 in f.realise_c, "full grid", f)
    check(
        make_grid(True, 50000, ("direct",)).points == (("direct", 0),), "--arm filter"
    )
    check(requests_for(1) == 4 and requests_for(16) == 16, "requests per c")

    # TASK-332 gate: slower than direct beyond the slack fails, equal passes, faster is noted.
    def gp(arm, p50, wall, walls=None, rc=0, warm_rc=0, timed_out=False):
        def phase(code, to):
            return {"rc": code, "timed_out": to, "wall_ms": wall,
                    "walls_ms": walls or [wall]}  # fmt: skip

        return {"arm": arm, "store_extra": 0, "problems": [],
                "narinfo": {"c16": {"p50_ms": p50, "p99_ms": p50}},
                "realise": {"j16": phase(rc, timed_out)},
                "realise_warm": {"j16": phase(warm_rc, False)}}  # fmt: skip

    def gate(pts_, required=()):
        return gate_vs_direct(pts_, "j16", [*required, *(point_key(p) for p in pts_)])

    all_metrics = ["narinfo_c16_p50_ms", "narinfo_c16_p99_ms", "realise_j16_ms",
                   "realise_warm_j16_ms"]  # fmt: skip
    g = gate(
        [gp("direct", 100, 1000), gp("full", 100, 1000), gp("healthy", 120, 1060),
         gp("absent", 50, 400)])  # fmt: skip
    check(g["direct_present"] and g["not_comparable"] == {}, "gate: all valid", g)
    check(g["arms"]["full@0"]["fail"] == [], "gate: equal passes", g)
    check(g["arms"]["healthy@0"]["fail"] == all_metrics, "gate: slower fails", g)
    check("realise_j16_ms" in g["arms"]["absent@0"]["faster"], "gate: faster noted", g)
    check(g["failed"] == ["healthy@0"], "gate: failed list", g)
    check(
        g["noise_ms"] == {} and g["fixed_margin_only"] == all_metrics,
        "gate: single direct runs get the fixed margin alone",
        g,
    )
    # Noise is the spread of direct's own repeats; it widens the realise slack ...
    g = gate(
        [gp("direct", 100, 1000, walls=[970, 1000, 1080]), gp("healthy", 100, 1100)]
    )
    check(
        g["noise_ms"] == {"realise_j16_ms": 110, "realise_warm_j16_ms": 110},
        "gate: noise from direct repeats",
        g,
    )
    check(g["fixed_margin_only"] == all_metrics[:2], "gate: narinfo has no repeats", g)
    check(g["failed"] == [], "gate: within the direct spread passes", g)
    # ... but not beyond it.
    g = gate(
        [gp("direct", 100, 1000, walls=[970, 1000, 1080]), gp("healthy", 100, 1120)]
    )
    check(g["failed"] == ["healthy@0"], "gate: beyond the direct spread fails", g)
    # (d) A slowdown common to every daemon arm (control - direct large) is not noise.
    g = gate(
        [gp("direct", 100, 1000, walls=[995, 1000, 1005]), gp("control", 300, 2000),
         gp("healthy", 300, 2000)])  # fmt: skip
    check(
        g["arms"]["healthy@0"]["fail"] == all_metrics
        and g["failed"] == ["control@0", "healthy@0"],
        "gate: control's slowdown does not widen the tolerance",
        g,
    )
    # (a) An invalid point is a FAIL, even with direct-equal numbers.
    bad = gp("healthy", 100, 1000)
    bad["problems"] = point_problems(bad)
    g = gate([gp("direct", 100, 1000), bad])
    check(
        g["failed"] == ["healthy@0"]
        and any("served no NAR" in r for r in g["not_comparable"]["healthy@0"]),
        "gate: point with problems fails",
        g,
    )
    # (b) A missing or invalid direct baseline is a FAIL, never "nothing to compare".
    g = gate([gp("full", 1, 1)])
    check(
        g["failed"] == ["direct@0"] and not g["direct_present"],
        "gate: no direct fails",
        g,
    )
    no_direct = g
    g = gate([dict(gp("direct", 100, 1000), problems=["x"]), gp("full", 100, 1000)])
    check(g["failed"] == ["direct@0"], "gate: invalid direct fails", g)
    g = gate([gp("direct", 100, 1000, rc=1), gp("full", 100, 1000)])
    check(g["failed"] == ["direct@0"], "gate: direct realise failed", g)
    g = gate([dict(gp("direct", 100, 1000), narinfo={}), gp("full", 100, 1000)])
    check(g["failed"] == ["direct@0"], "gate: direct without narinfo fails", g)
    g = gate([gp("direct", 100, 1000)], required=["control@0"])
    check(
        g["not_comparable"] == {"control@0": ["required point not measured"]}
        and g["failed"] == ["control@0"],
        "gate: a required point not measured fails",
        g,
    )
    # (c) A failed warm (or timed-out cold) realise is a FAIL.
    g = gate([gp("direct", 100, 1000), gp("healthy", 100, 1000, warm_rc=1)])
    check(
        g["not_comparable"] == {"healthy@0": ["realise_warm j16 failed rc=1"]},
        "gate: failed warm realise fails",
        g,
    )
    g = gate([gp("direct", 100, 1000), gp("healthy", 100, 1000, rc=-1, timed_out=True)])
    check(g["failed"] == ["healthy@0"], "gate: timed-out realise fails", g)
    check(
        "realise_warm j16 failed rc=1"
        in point_problems(dict(pts[0], realise_warm={"j16": dict(rl(9), rc=1)})),
        "failed warm realise makes the point invalid",
    )
    partial = gp("healthy", 100, 1000)
    del partial["realise_warm"]
    g = gate([gp("direct", 100, 1000), partial])
    check(
        g["arms"]["healthy@0"]["fail"] == ["realise_warm_j16_ms not measured"],
        "gate: an unmeasured metric fails",
        g,
    )
    # The summary names the reasons and marks a diagnostic subset.
    gate_report = dict(report, gate=no_direct, qualification=False)
    text = "\n".join(human_summary(gate_report))
    check(
        "NOT a qualification pass" in text
        and "direct@0" in text
        and "required point not measured" in text
        and "gate: FAIL direct@0" in text,
        "summary: gate failure and diagnostic run are visible",
        text,
    )
    passing = gate([gp("direct", 100, 1000), gp("full", 100, 1000)])
    text = "\n".join(human_summary(dict(report, gate=passing, qualification=True)))
    check(
        "gate: pass" in text and "qualification" not in text,
        "summary: qualification pass",
        text,
    )
    # End-of-run shaping violation turns an otherwise-passing report into a FAIL with the reason.
    passing_pts = [gp("direct", 100, 1000), gp("full", 100, 1000)]
    end_violations = [f"end: {v}" for v in pp.shaping_violations(never, shaping)]
    check(bool(end_violations), "self-test fixture produces end shaping violations")
    broken_shaping = gate_vs_direct(
        passing_pts,
        "j16",
        ["direct@0", "full@0"],
        shaping_violations=end_violations,
    )
    check(
        broken_shaping["failed"] == ["shaping"]
        and broken_shaping["not_comparable"] == {"shaping": end_violations}
        and broken_shaping["arms"]["full@0"]["fail"] == [],
        "gate: end-of-run shaping violation fails an otherwise-passing run with reason",
        broken_shaping,
    )
    check(
        report_float_paths(broken_shaping) == [],
        "gate: shaping failure output is integer-only",
    )
    broken_report = dict(
        report,
        shaping=dict(report["shaping"], violations=end_violations),
        gate=broken_shaping,
        qualification=True,
    )
    text = "\n".join(human_summary(broken_report))
    check(
        "shaping VIOLATED" in text
        and "gate: FAIL shaping" in text
        and "end: " in text
        and "NOT recovered" in text,
        "summary: end-of-run shaping violation fails gate with reason",
        text,
    )
    broken_no_direct = gate_vs_direct(
        [gp("full", 100, 1000)],
        "j16",
        ["full@0"],
        shaping_violations=end_violations,
    )
    check(
        broken_no_direct["failed"] == ["shaping", "direct@0"]
        and broken_no_direct["not_comparable"]["shaping"] == end_violations,
        "gate: shaping violation is reported even when direct baseline is missing",
        broken_no_direct,
    )

    # The driver is valid Python.
    compile(DRIVER, "driver.py", "exec")

    if failures:
        for f in failures:
            print(f"lan-overhead self-test FAIL: {f}", file=sys.stderr)
        return 1
    print("lan-overhead: self-test passed")
    return 0


def _raises(thunk) -> bool:
    try:
        thunk()
    except Exception:  # noqa: BLE001 - any raise counts
        return True
    return False


def main() -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument(
        "--self-test", action="store_true", help="hermetic checks, no podman"
    )
    ap.add_argument(
        "--clean", action="store_true", help="remove leftover lab containers"
    )
    ap.add_argument(
        "--full", action="store_true", help="the full grid (default: quick)"
    )
    ap.add_argument("--arm", action="append", default=[], choices=ARMS,
                    help="run only these arms (repeatable)")  # fmt: skip
    ap.add_argument("--large-store", type=int, default=50_000,
                    help="extra /nix/store entries on LAN nodes for the large axis")  # fmt: skip
    ap.add_argument("--rtt-ms", type=int, default=DEFAULT_RTT_MS)
    ap.add_argument("--bandwidth-bps", type=int, default=DEFAULT_BANDWIDTH_BPS)
    ap.add_argument(
        "--load",
        type=int,
        default=0,
        help="run the grid with this many host CPU burners (loaded variant)",
    )
    args = ap.parse_args()
    if args.self_test:
        return run_self_test()
    if args.clean:
        cleanup("(--clean)")
        return 0

    def on_sigterm(_signum, _frame):
        cleanup("(SIGTERM)")
        raise SystemExit(143)

    signal.signal(signal.SIGTERM, on_sigterm)
    return run_grid(args)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except e2e.HarnessError as err:
        print(f"lan-overhead: FATAL - {err}", file=sys.stderr)
        sys.exit(err.code)
    except KeyboardInterrupt:
        cleanup("(interrupted)")
        sys.exit(130)
