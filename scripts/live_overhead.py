#!/usr/bin/env python3
"""Measure the overhead a RUNNING nix-p2p daemon adds over fetching straight from the
public cache, on a live host, without root. Reports only; gates nothing.

Modes:

  narinfo  Narinfo latency for paths this tool has never requested before, sequential,
           three arms: `direct` (the public cache), `control` (a temporary
           `--profile upstream-only` instance of the deployed daemon binary in front of
           the deployed daemon's own upstream, i.e. pure proxy cost) and `daemon` (the
           deployed one). Then a concurrency sweep over the same three arms: if the
           daemon's latency grows with concurrency while its throughput stays flat,
           something serializes.
  realise  Nix-level A/B: realise a closure into a PRIVATE chroot store
           (`nix-store --store DIR`, owned by the caller, so the substituters are ours
           and the host store is untouched). Arms `direct` (public cache only) and
           `p2p` (daemon at priority 10, public cache at 50: the production chain).
           Before each run the store is emptied with `--delete --ignore-liveness`
           (host processes otherwise pin glibc & co. as runtime roots) and checked
           empty; Nix gets a fresh client narinfo cache.
  hitrate  Peer-hit statistics from the deployed daemon's journal over a time window.

Limits, stated so results are not over-read:
  * The daemon's narinfo disk cache (the unit's state directory) is not ours to clear,
    so a path is cold for the daemon only the FIRST time it is requested. This tool
    keeps a ledger (WORKDIR/requested-hashes) of every hash it sent to the daemon;
    narinfo mode never reuses one, and realise mode reports how many closure paths are
    already in it. Requests by the host's own Nix are invisible to the ledger.
  * One curl process per request: `direct` pays TCP+TLS each time, while the daemon
    and control reuse upstream connections. daemon-vs-control is like-for-like
    (both plain HTTP on loopback); direct-vs-daemon is indicative only.
  * Provenance counters read the daemon journal over the run's time window, so other
    traffic through the daemon in that window is counted too. Completed peer-served
    NARs are counted from `daemon: substituted ... source=peer...` lines.
  * The private store substitutes in the calling process, not via nix-daemon; the
    substitution code is the same.

All timings are integer milliseconds from time.monotonic_ns (owner no-floats rule).
"""

from __future__ import annotations

import argparse
import json
import os
import random
import re
import shlex
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PUBLIC = "https://cache.nixos.org"


def now_ms() -> int:
    return time.monotonic_ns() // 1_000_000


def pct(xs: list[int], num: int, den: int) -> int:
    s = sorted(xs)
    return s[min(len(s) - 1, len(s) * num // den)]


def summary(xs: list[int]) -> str:
    if not xs:
        return "n=0"
    return f"n={len(xs)} p50={pct(xs, 1, 2)} p90={pct(xs, 9, 10)} max={max(xs)} sum={sum(xs)}"


def run_out(args: list[str], **kw) -> str:
    """stdout of a command that must succeed; its stderr goes to the terminal."""
    return subprocess.run(
        args, check=True, stdout=subprocess.PIPE, text=True, **kw
    ).stdout


def closure(root: str) -> list[dict]:
    info = json.loads(
        run_out(["nix", "path-info", "--store", PUBLIC, "--json", "-r", root])
    )
    return (
        info if isinstance(info, list) else [dict(v, path=k) for k, v in info.items()]
    )


def resolve(target: str) -> str:
    if target.startswith("/nix/store/"):
        return target
    path = run_out(["nix", "eval", "--raw", f"nixpkgs#{target}.outPath"])
    print(f"# {target} -> {path}")
    return path


def store_hash(path: str) -> str:
    return Path(path).name[:32]


def get_ms(url: str) -> tuple[int, int]:
    """(http status, elapsed ms) for one GET, body discarded. Status 0 = transport failure."""
    t0 = now_ms()
    out = subprocess.run(
        ["curl", "-sS", "-o", "/dev/null", "-m", "120", "-w", "%{http_code}", url],
        capture_output=True,
        text=True,
    ).stdout
    return int(out or 0), now_ms() - t0


def deployed(
    unit: str, need: tuple[str, ...] = ("bin", "listen", "upstream")
) -> dict[str, str]:
    """Binary, --listen and --upstream of the deployed daemon unit's ExecStart."""
    out = run_out(["systemctl", "show", "-p", "ExecStart", "--value", unit])
    m = re.search(r"argv\[\]=([^;]+);", out)
    if not m:
        sys.exit(
            f"cannot parse ExecStart of {unit}; pass --daemon/--control-upstream/--control-bin"
        )
    argv = shlex.split(m.group(1))
    if not argv:
        sys.exit(
            f"cannot parse ExecStart of {unit}; pass --daemon/--control-upstream/--control-bin"
        )
    flags: dict[str, str] = {}
    i = 1
    while i < len(argv):
        tok = argv[i]
        if tok.startswith("--"):
            if "=" in tok:
                k, v = tok.split("=", 1)
                flags[k] = v
                i += 1
                continue
            if i + 1 < len(argv) and not argv[i + 1].startswith("--"):
                flags[tok] = argv[i + 1]
                i += 2
                continue
        i += 1
    flag_for = {"listen": "--listen", "upstream": "--upstream"}
    missing = [
        flag_for[k] for k in need if k in flag_for and not flags.get(flag_for[k])
    ]
    if missing:
        sys.exit(
            f"{unit} ExecStart lacks {' '.join(missing)}; pass --daemon/--control-upstream"
        )
    res = {"bin": argv[0]}
    if flags.get("--listen"):
        res["listen"] = flags["--listen"]
    if flags.get("--upstream"):
        res["upstream"] = flags["--upstream"]
    return res


def resolve_deployed(a: argparse.Namespace) -> None:
    """Fill CLI options omitted by the caller from the systemd unit."""
    if a.mode == "hitrate":
        return
    need: list[str] = []
    if not a.daemon:
        need.append("listen")
    if a.mode == "narinfo":
        if not a.control_upstream:
            need.append("upstream")
        if not a.control_bin:
            need.append("bin")
    if not need:
        return
    unit = deployed(a.unit, tuple(need))
    if not a.daemon:
        a.daemon = f"http://{unit['listen']}"
    if a.mode == "narinfo":
        if not a.control_upstream:
            a.control_upstream = unit["upstream"]
        if not a.control_bin:
            a.control_bin = unit["bin"]


class Ledger:
    """Hashes this tool has already sent to the daemon (so they are no longer cold for it)."""

    def __init__(self, workdir: Path):
        self.path = workdir / "requested-hashes"
        self.seen = set(self.path.read_text().split()) if self.path.exists() else set()

    def add(self, hashes: list[str]) -> None:
        new = [h for h in hashes if h not in self.seen]
        self.seen.update(new)
        with self.path.open("a") as f:
            f.writelines(h + "\n" for h in new)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def start_control(binary: str, upstream: str, log) -> tuple[subprocess.Popen, str]:
    port = free_port()
    proc = subprocess.Popen(
        [binary, "--listen", f"127.0.0.1:{port}", "--upstream", upstream]
        + ["--profile", "upstream-only", "--no-narinfo-cache"],
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    url = f"http://127.0.0.1:{port}"
    for _ in range(50):
        if get_ms(f"{url}/nix-cache-info")[0] == 200:
            return proc, url
        time.sleep(0.1)
    proc.kill()
    sys.exit(f"control daemon did not come up; see {log.name}")


def cmd_narinfo(a: argparse.Namespace) -> None:
    work = Path(a.workdir)
    ledger = Ledger(work)
    print(f"# seed={a.seed} daemon={a.daemon} control-upstream={a.control_upstream}")
    paths = sorted({p["path"] for r in a.root for p in closure(resolve(r))})
    fresh = [
        store_hash(p)
        for p in paths
        if not os.path.exists(p) and store_hash(p) not in ledger.seen
    ]
    random.Random(a.seed).shuffle(fresh)
    need = a.paths + sum(max(c * 2, 8) for c in a.concurrency)
    if len(fresh) < need:
        sys.exit(
            f"only {len(fresh)} never-requested paths absent from the host; need {need}. Add --root closures"
        )
    hashes = fresh[:need]
    ledger.add(hashes)
    with (work / "control.log").open("w") as log:
        proc, control = start_control(a.control_bin, a.control_upstream, log)
        try:
            arms = {"direct": PUBLIC, "control": control, "daemon": a.daemon}
            names = list(arms)
            res: dict[str, list[int]] = {k: [] for k in names}
            bad: dict[str, int] = {k: 0 for k in names}
            for i, h in enumerate(hashes[: a.paths]):
                # Rotate the order so no arm always warms the CDN edge for the others.
                for arm in names[i % 3 :] + names[: i % 3]:
                    code, ms = get_ms(f"{arms[arm]}/{h}.narinfo")
                    if code == 200:
                        res[arm].append(ms)
                    else:
                        bad[arm] += 1
            print(
                f"narinfo, {a.paths} never-requested paths, sequential (ms, 200s only):"
            )
            for arm in names:
                print(f"  {arm:8} {summary(res[arm])} non200={bad[arm]}")
            # Same batch for every arm; the daemon goes FIRST (cold for it), so any CDN-edge
            # warming favours the others and the daemon's reported overhead errs high.
            print("concurrency sweep (ms, 200s only):")
            rest = hashes[a.paths :]
            for c in a.concurrency:
                k = max(c * 2, 8)
                batch, rest = rest[:k], rest[k:]
                for arm in ("daemon", "control", "direct"):
                    t0 = now_ms()
                    with ThreadPoolExecutor(c) as ex:
                        got = list(
                            ex.map(lambda h: get_ms(f"{arms[arm]}/{h}.narinfo"), batch)
                        )
                    wall = now_ms() - t0
                    ok = [ms for code, ms in got if code == 200]
                    print(
                        f"  {arm:8} P={c:<3} reqs={k} wall={wall} ok_per_s={len(ok) * 1000 // max(wall, 1)} "
                        f"{summary(ok)} non200={k - len(ok)}"
                    )
        finally:
            proc.terminate()
            proc.wait()


def journal(unit: str, since: str, until: str | None = None) -> list[str]:
    args = [
        "journalctl",
        "--no-pager",
        "-o",
        "short-iso-precise",
        "-u",
        unit,
        "--since",
        since,
    ]
    if until:
        args += ["--until", until]
    p = subprocess.run(args, capture_output=True, text=True)
    if p.returncode != 0:
        sys.exit(
            f"cannot read the journal of {unit} (rc={p.returncode}): {p.stderr.strip()}"
        )
    lines = [
        line for line in p.stdout.splitlines() if line and not line.startswith("-- ")
    ]
    if not lines:
        window = f"since {since}" + (f" until {until}" if until else "")
        print(
            f"warning: journal of {unit} has no entries ({window})",
            file=sys.stderr,
        )
    return lines


PEER_SUBST_RE = re.compile(r"daemon: substituted path=/nar/\S+ source=peer(?::\S+)? ")


def provenance(lines: list[str], nix_err: str) -> dict:
    return {
        "provider_found": sum("daemon: discovered" in line for line in lines),
        "peer_served": sum(bool(PEER_SUBST_RE.search(line)) for line in lines),
        "declined_busy": sum(
            "in-flight budget is full); falling" in line for line in lines
        ),
        "nix_404_retries": nix_err.count("does not exist in binary cache"),
    }


# A store-dir entry must have the /nix/store/<hash>-<name> shape; anything else
# (`.lock`, `.links`, temp dirs) is not a store path and must never reach --delete.
# Nix's name grammar allows dots, so a lock file has a path's shape and needs its
# own exclusion.
STORE_ENTRY = re.compile(r"[0-9a-z]{32}-[a-zA-Z0-9+._?=-]+")


def store_entries(store: Path) -> list[str]:
    d = store / "nix/store"
    if not d.is_dir():
        return []
    return [
        e for e in os.listdir(d) if STORE_ENTRY.fullmatch(e) and not e.endswith(".lock")
    ]


def private_store(workdir: str, arm: str) -> Path:
    """Validate both the physical store and the Nix state used by --delete."""
    if arm not in {"direct", "p2p"}:
        sys.exit(f"unknown benchmark arm {arm!r}")
    work = Path(workdir).resolve()
    store = work / f"store-{arm}"

    # The child process will reopen these paths by name. Don't let another
    # account swap the private root between validation and execution.
    def check_directory(directory: Path) -> None:
        try:
            info = directory.lstat()
        except FileNotFoundError:
            return
        if stat.S_ISLNK(info.st_mode):
            sys.exit(f"{directory} is a symlink; refusing to delete through it")
        if not stat.S_ISDIR(info.st_mode):
            sys.exit(f"{directory} is not a directory")
        if info.st_uid != os.geteuid() or info.st_mode & 0o022:
            sys.exit(f"{directory} must be owned and writable only by this user")

    check_directory(work)
    check_directory(store)
    # Inspect the layout in parent-first order. Do not descend into store
    # outputs or GC roots, where symlinks are legitimate.
    for relative in (
        "nix",
        "nix/store",
        "nix/store/.links",
        "nix/var",
        "nix/var/nix",
        "nix/var/nix/db",
        "nix/var/nix/gcroots",
        "nix/var/nix/profiles",
        "nix/var/nix/temproots",
    ):
        check_directory(store / relative)
    db = store / "nix/var/nix/db"
    if db.is_dir() and any(entry.is_symlink() for entry in db.iterdir()):
        sys.exit(f"{db} contains a symlink; refusing to access the store database")
    return store


def store_uri(store: Path) -> str:
    """Keep the entire root in a single unambiguous Nix query parameter."""
    if not store.is_absolute() or re.search(r"[&%+#?\x00-\x1f]", str(store)):
        sys.exit(f"unsafe local store URI root {store!s}")
    return f"local?root={store}"


def realise_once(a: argparse.Namespace, arm: str, path: str, tag: str) -> dict:
    subs = PUBLIC if arm == "direct" else f"{a.daemon}?priority=10 {PUBLIC}?priority=50"
    work = Path(a.workdir)
    store = private_store(a.workdir, arm)
    uri = store_uri(store)
    store.mkdir(mode=0o700, exist_ok=True)
    live = store_entries(store)
    if live:
        # run_out: Nix's stderr stays visible if the delete fails.
        run_out(
            ["nix-store", "--store", uri, "--delete", "--ignore-liveness"]
            + [f"/nix/store/{e}" for e in live]
        )
    if store_entries(store):
        sys.exit(f"{store} is not empty after delete; refusing to time a warm store")
    cache = tempfile.mkdtemp(prefix=f"{tag}-", dir=work / "client-cache")
    since = time.strftime("%Y-%m-%d %H:%M:%S")
    t0 = now_ms()
    p = subprocess.run(
        [
            "nix-store",
            "--store",
            uri,
            "--realise",
            path,
            "--option",
            "substituters",
            subs,
        ]
        + [
            "--option",
            "max-jobs",
            "0",
            "--option",
            "max-substitution-jobs",
            str(a.jobs),
        ],
        env=dict(os.environ, XDG_CACHE_HOME=cache),
        capture_output=True,
        text=True,
    )
    wall = now_ms() - t0
    shutil.rmtree(cache, ignore_errors=True)
    err_log = work / "logs" / f"{tag}-{arm}.nix.err"
    err_log.write_text(p.stderr)
    rec = {
        "tag": tag,
        "arm": arm,
        "rc": p.returncode,
        "wall_ms": wall,
        "nix_stderr": str(err_log),
    }
    if arm == "p2p":
        time.sleep(1)  # let the daemon's completion lines reach the journal
        rec.update(provenance(journal(a.unit, since), p.stderr))
    print(json.dumps(rec), flush=True)
    return rec


def cmd_realise(a: argparse.Namespace) -> None:
    work = Path(a.workdir)
    (work / "client-cache").mkdir(exist_ok=True)
    (work / "logs").mkdir(exist_ok=True)
    ledger = Ledger(work)
    for target in a.root:
        path = resolve(target)
        cl = closure(path)
        hashes = [store_hash(x["path"]) for x in cl]
        print(
            f"# {path}: {len(cl)} paths, narSize={sum(x['narSize'] for x in cl) >> 20}MiB, "
            f"download={sum(x.get('downloadSize') or 0 for x in cl) >> 20}MiB, "
            f"absent-from-host={sum(not os.path.exists(x['path']) for x in cl)}, "
            f"already-requested-by-this-tool={sum(h in ledger.seen for h in hashes)}"
        )
        recs = []
        for i in range(a.runs):
            # Pair 0 runs p2p first: the only run that can be cold for the daemon.
            for arm in ["p2p", "direct"] if i % 2 == 0 else ["direct", "p2p"]:
                recs.append(realise_once(a, arm, path, f"{Path(path).name[33:]}-{i}"))
                if arm == "p2p":
                    ledger.add(hashes)
        first = recs[0]
        print(f"  p2p first run (pair 0): wall_ms={first['wall_ms']} rc={first['rc']}")
        for arm, rs in (
            ("direct", [r for r in recs if r["arm"] == "direct"]),
            ("p2p later", [r for r in recs[1:] if r["arm"] == "p2p"]),
        ):
            ok = [r["wall_ms"] for r in rs if r["rc"] == 0]
            print(f"  {arm:9} wall_ms {summary(ok)} failures={len(rs) - len(ok)}")


def cmd_hitrate(a: argparse.Namespace) -> None:
    lines = journal(a.unit, a.since, a.until)
    fetched = [
        line
        for line in lines
        if re.search(r"daemon: (substituted|substitution-aborted) path=/nar/", line)
    ]
    print(
        f"journal of {a.unit} since {a.since}"
        + (f" until {a.until}" if a.until else "")
    )
    print(f"  NAR fetches completed or aborted : {len(fetched)}")
    peer = sum(bool(PEER_SUBST_RE.search(x)) for x in fetched)
    print(f"  served by a peer (completed)      : {peer}")
    print(
        f"  provider found by lookup          : {sum('daemon: discovered' in x for x in lines)}"
    )
    print(
        f"  no provider (directory miss)      : {sum('no provider holds' in x for x in lines)}"
    )
    print(
        f"  provider found but unreachable    : {sum('NAR fetch UNREACHABLE' in x for x in lines)}"
    )
    print(
        f"  provider declined (busy)          : {sum('in-flight budget is full); falling' in x for x in lines)}"
    )


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument(
        "--unit", default="nix-p2p-daemon", help="systemd unit of the deployed daemon"
    )
    ap.add_argument(
        "--daemon",
        help="the daemon's substituter URL (default: from the unit's --listen)",
    )
    ap.add_argument(
        "--workdir",
        default=os.path.join(
            os.environ.get("XDG_CACHE_HOME", os.path.expanduser("~/.cache")),
            "nix-p2p-live-overhead",
        ),
    )
    sub = ap.add_subparsers(dest="mode", required=True)
    n = sub.add_parser("narinfo", help="narinfo latency + concurrency sweep")
    n.add_argument(
        "--root",
        nargs="+",
        default=["texliveSmall"],
        help="closures to draw paths from (attr or store path)",
    )
    n.add_argument("--paths", type=int, default=40)
    n.add_argument("--concurrency", type=int, nargs="+", default=[1, 8, 24])
    n.add_argument(
        "--control-upstream",
        help="upstream for the control arm (default: the unit's --upstream)",
    )
    n.add_argument(
        "--control-bin",
        help="daemon-libp2p for the control arm (default: the unit's binary)",
    )
    n.add_argument("--seed", type=int, default=int(time.time()))
    r = sub.add_parser("realise", help="Nix-level closure A/B into private stores")
    r.add_argument(
        "--root", nargs="+", default=["php"], help="closure roots (attr or store path)"
    )
    r.add_argument(
        "--runs", type=int, default=3, help="A/B pairs per root; pair 0 runs p2p first"
    )
    r.add_argument("--jobs", type=int, default=16, help="max-substitution-jobs")
    h = sub.add_parser("hitrate", help="peer-hit statistics from the daemon journal")
    h.add_argument("--since", default="-7d")
    h.add_argument("--until")
    a = ap.parse_args()
    Path(a.workdir).mkdir(mode=0o700, parents=True, exist_ok=True)
    resolve_deployed(a)
    {"narinfo": cmd_narinfo, "realise": cmd_realise, "hitrate": cmd_hitrate}[a.mode](a)


if __name__ == "__main__":
    main()
