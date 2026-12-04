#!/usr/bin/env python3
"""Host-side inputs for the NixOS VM tournament (nixos/vm-tournament-test.nix).

The VM test is hermetic, so everything it knows about the real cache.nixos.org comes
from two committed files that this script writes:

  lock     nixos/vm-tournament/closure.json: the closure of `nixpkgs#<attr>` at the
           flake's locked nixpkgs, with every narinfo VERBATIM as cache.nixos.org
           serves it. The test serves these narinfos and the real .nar.zst bodies
           (fixed-output fetches keyed by each narinfo's FileHash), so sizes,
           compression and cache.nixos.org-1 signatures are the real ones.
           One exception: cache.nixos.org stores NARs by NarHash, and a NAR shared
           with a later upload can be served recompressed, so its narinfo's
           FileHash/FileSize no longer match the file (many texlive paths). Lock
           downloads every NAR (`nix-prefetch-url`, which also warms the store for
           the test's fetches) and rewrites those two unsigned fields to the file
           actually served, listing the paths under `file_hash_patched`. The
           signature covers neither field.

  measure  nixos/vm-tournament/cdn-link.json: what this host sees of cache.nixos.org.
           RTT = median time to first byte of NARINFO_SAMPLES narinfo GETs of locked
           paths over one kept-alive HTTPS connection (one request costs one round
           trip plus the CDN's service time, which is what Nix pays per narinfo).
           Bandwidth = body bytes / body time of ONE multi-MB NAR download (the
           locked NAR whose FileSize is closest to BANDWIDTH_NAR_TARGET_BYTES). The
           test shapes its upstream link with exactly these two integers.

All recorded numbers are integers (ms, bytes, bytes/s); no float reaches the JSON.
Run inside the dev shell with network: `just vm-tournament-lock` / `-measure`.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime
import http.client
import json
import random
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "nixos" / "vm-tournament"
CLOSURE_JSON = OUT_DIR / "closure.json"


def closure_json_for(attr: str) -> Path:
    """mpv (the default tournament closure) keeps closure.json; others closure-<attr>.json."""
    return CLOSURE_JSON if attr == "mpv" else OUT_DIR / f"closure-{attr}.json"


CDN_LINK_JSON = OUT_DIR / "cdn-link.json"
CDN_HOST = "cache.nixos.org"
NARINFO_SAMPLES = 20
BANDWIDTH_NAR_TARGET_BYTES = 16 * 1024 * 1024
HTTP_TIMEOUT_S = 60


# ---- pure core --------------------------------------------------------------


def parse_narinfo(text: str) -> dict[str, str]:
    """`Key: value` lines -> dict. Fails on a line without the separator."""
    fields: dict[str, str] = {}
    for line in text.splitlines():
        if not line:
            continue
        key, sep, value = line.partition(": ")
        if not sep:
            raise ValueError(f"malformed narinfo line: {line!r}")
        fields[key] = value
    return fields


def median_int(values: list[int]) -> int:
    """Lower median, integer (an even count does not average into a fraction)."""
    if not values:
        raise ValueError("median of no samples")
    ordered = sorted(values)
    return ordered[(len(ordered) - 1) // 2]


def store_hash(store_path: str) -> str:
    return store_path.removeprefix("/nix/store/")[:32]


def pick_bandwidth_nar(narinfos: dict[str, str], target_bytes: int) -> tuple[str, int]:
    """(URL, FileSize) of the locked NAR whose compressed size is closest to target."""
    best = min(
        (parse_narinfo(t) for t in narinfos.values()),
        key=lambda f: abs(int(f["FileSize"]) - target_bytes),
    )
    return best["URL"], int(best["FileSize"])


def bandwidth_bytes_per_s(body_bytes: int, body_ns: int) -> int:
    if body_ns <= 0:
        raise ValueError("non-positive body time")
    return body_bytes * 1_000_000_000 // body_ns


def self_test() -> None:
    info = "StorePath: /nix/store/abc-x\nURL: nar/h.nar.zst\nFileSize: 10\n"
    assert parse_narinfo(info)["URL"] == "nar/h.nar.zst"
    try:
        parse_narinfo("garbage")
    except ValueError:
        pass
    else:
        raise AssertionError("parse_narinfo accepted a malformed line")
    assert median_int([5, 1, 3]) == 3 and median_int([4, 1, 3, 2]) == 2
    assert store_hash("/nix/store/" + "a" * 32 + "-n") == "a" * 32
    infos = {"a": "URL: nar/a\nFileSize: 100\n", "b": "URL: nar/b\nFileSize: 900\n"}
    assert pick_bandwidth_nar(infos, 800) == ("nar/b", 900)
    assert bandwidth_bytes_per_s(1000, 500_000_000) == 2000
    info = (
        "StorePath: /nix/store/abc-x\nFileHash: sha256:old\nFileSize: 1\nNarSize: 5\n"
    )
    patched = parse_narinfo(patch_file_fields(info, "new", 7))
    assert patched["FileHash"] == "sha256:new" and patched["FileSize"] == "7"
    assert patched["NarSize"] == "5"
    assert closure_json_for("mpv") == CLOSURE_JSON
    assert closure_json_for("graphviz").name == "closure-graphviz.json"
    print("vm_tournament_cdn self-test: ok")


# ---- IO ---------------------------------------------------------------------


def timed_get(
    conn: http.client.HTTPSConnection, path: str
) -> tuple[int, bytes, int, int]:
    """GET on a kept-alive connection -> (status, body, ttfb_ns, body_ns)."""
    t0 = time.monotonic_ns()
    conn.request("GET", path)
    resp = conn.getresponse()
    t1 = time.monotonic_ns()
    body = resp.read()
    t2 = time.monotonic_ns()
    return resp.status, body, t1 - t0, t2 - t1


def patch_file_fields(text: str, file_hash_nix32: str, file_size: int) -> str:
    """Set FileHash/FileSize of a narinfo to the served file (both are unsigned)."""
    out = []
    for line in text.splitlines():
        if line.startswith("FileHash: "):
            line = f"FileHash: sha256:{file_hash_nix32}"
        elif line.startswith("FileSize: "):
            line = f"FileSize: {file_size}"
        out.append(line)
    return "\n".join(out) + "\n"


def served_file(url: str) -> tuple[str, int]:
    """(nix32 sha256, size) of the file cache.nixos.org serves at `url`."""
    out = subprocess.run(
        ["nix-prefetch-url", "--type", "sha256", "--print-path", f"https://{CDN_HOST}/{url}"],
        check=True, capture_output=True, text=True,
    ).stdout.split()  # fmt: skip
    return out[0], Path(out[1]).stat().st_size


def closure_paths(root: str) -> list[str]:
    out = subprocess.run(
        ["nix", "path-info", "--recursive", "--store", f"https://{CDN_HOST}", root],
        check=True, capture_output=True, text=True,
    ).stdout  # fmt: skip
    return sorted(p for p in out.split() if p)


def cmd_lock(attr: str) -> None:
    root = subprocess.run(
        ["nix", "eval", "--raw", "--inputs-from", str(ROOT), f"nixpkgs#{attr}.outPath"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()  # fmt: skip
    paths = closure_paths(root)
    conn = http.client.HTTPSConnection(CDN_HOST, timeout=HTTP_TIMEOUT_S)
    narinfos: dict[str, str] = {}
    for path in paths:
        status, body, _, _ = timed_get(conn, f"/{store_hash(path)}.narinfo")
        if status != 200:
            sys.exit(
                f"lock: {path}: narinfo HTTP {status}; closure is not fully cached"
            )
        text = body.decode("utf-8")
        if parse_narinfo(text)["StorePath"] != path:
            sys.exit(f"lock: narinfo for {path} names another StorePath")
        narinfos[path] = text
    patched = []
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        served = pool.map(
            lambda t: served_file(parse_narinfo(t)["URL"]), narinfos.values()
        )
        for (path, text), (file_hash, file_size) in zip(list(narinfos.items()), served):
            fields = parse_narinfo(text)
            if (
                fields["FileHash"] != f"sha256:{file_hash}"
                or int(fields["FileSize"]) != file_size
            ):
                narinfos[path] = patch_file_fields(text, file_hash, file_size)
                patched.append(path)
    doc = {
        "attr": attr,
        "root": root,
        "source": f"https://{CDN_HOST}",
        "locked_at_utc": datetime.datetime.now(datetime.UTC).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "narinfos": narinfos,
        "file_hash_patched": sorted(patched),
    }
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    out = closure_json_for(attr)
    out.write_text(json.dumps(doc, indent=1, sort_keys=True) + "\n")
    file_bytes = sum(int(parse_narinfo(t)["FileSize"]) for t in narinfos.values())
    print(
        f"locked {root}: {len(paths)} paths, {file_bytes // 2**20} MiB compressed, "
        f"{len(patched)} FileHash/FileSize patched "
        f"-> {out.relative_to(ROOT)}"
    )


def cmd_measure() -> None:
    narinfos = json.loads(CLOSURE_JSON.read_text())["narinfos"]
    # A fixed-seed sample keeps the paths reproducible; whether the CDN edge already
    # holds them is outside our control and is part of what the host really sees.
    sample = random.Random(340).sample(sorted(narinfos), NARINFO_SAMPLES)
    conn = http.client.HTTPSConnection(CDN_HOST, timeout=HTTP_TIMEOUT_S)
    conn.connect()
    ttfb_ms: list[int] = []
    for path in sample:
        status, _, ttfb_ns, _ = timed_get(conn, f"/{store_hash(path)}.narinfo")
        if status != 200:
            sys.exit(f"measure: narinfo for {path}: HTTP {status}")
        ttfb_ms.append(ttfb_ns // 1_000_000)
    nar_url, nar_file_size = pick_bandwidth_nar(narinfos, BANDWIDTH_NAR_TARGET_BYTES)
    status, body, nar_ttfb_ns, nar_body_ns = timed_get(conn, f"/{nar_url}")
    if status != 200 or len(body) != nar_file_size:
        sys.exit(
            f"measure: {nar_url}: HTTP {status}, {len(body)} B (want {nar_file_size})"
        )
    doc = {
        "measured_at_utc": datetime.datetime.now(datetime.UTC).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "host": socket.gethostname(),
        "cdn": f"https://{CDN_HOST}",
        "method": (
            f"rtt_ms = median TTFB of {NARINFO_SAMPLES} narinfo GETs on one kept-alive "
            "HTTPS/1.1 connection; bandwidth = body bytes / body time of one NAR GET"
        ),
        "narinfo_ttfb_ms_samples": ttfb_ms,
        "rtt_ms": median_int(ttfb_ms),
        "bandwidth_nar_url": nar_url,
        "bandwidth_nar_bytes": len(body),
        "bandwidth_nar_ttfb_ms": nar_ttfb_ns // 1_000_000,
        "bandwidth_nar_body_ms": nar_body_ns // 1_000_000,
        "bandwidth_bytes_per_s": bandwidth_bytes_per_s(len(body), nar_body_ns),
    }
    CDN_LINK_JSON.write_text(json.dumps(doc, indent=1) + "\n")
    print(json.dumps(doc, indent=1))


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    lock = sub.add_parser(
        "lock", help="lock the closure's narinfos from cache.nixos.org"
    )
    lock.add_argument("--attr", default="mpv", help="nixpkgs attribute (default: mpv)")
    sub.add_parser("measure", help="measure RTT + bandwidth to cache.nixos.org")
    sub.add_parser("self-test", help="test the pure helpers")
    args = ap.parse_args()
    if args.cmd == "lock":
        cmd_lock(args.attr)
    elif args.cmd == "measure":
        cmd_measure()
    else:
        self_test()


if __name__ == "__main__":
    main()
