#!/usr/bin/env python3
"""Summarise VM tournament results (TASK-335) into one markdown table.

Usage: vm_tournament_summary.py LABEL=RESULT_DIR [LABEL=RESULT_DIR ...]
       vm_tournament_summary.py --journal LABEL=RESULT_DIR ...

Each RESULT_DIR holds results.json (and host-loadavg.txt) as written by
`just vm-tournament`. One row per (label, arm): cold/warm median ms, % of direct,
median peer-served NARs cold/warm, median narinfos answered from the LAN, and,
when the harness recorded them, median peer daemon CPU ms per realise and the
peer settle time after it acquired its share. Integer output only.

--journal reads the daemon journals next to results.json (or in the Nix output named
by out-path.txt): LAN-answered narinfo latency p50/p90 (NARINFO-RACE from_lan=true),
upstream-answered p50, holdings full sets pushed and their bytes, background
admission batches and their total time, and the store index build time.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path


def median(values: list[int]) -> int:
    ordered = sorted(values)
    return ordered[(len(ordered) - 1) // 2]


def peer_nars(run: dict) -> int:
    peer = run["journal"]["peer"]
    return peer["nar_served_process"] + peer["nar_served_memory"]


def cpu(run: dict, node: str) -> int | None:
    usage = run.get("daemon_usage", {}).get(node)
    return None if usage is None else usage["daemon_cpu_ms"]


def fmt_pair(cold: list[int | None], warm: list[int | None]) -> str:
    def one(v: list[int | None]) -> str:
        known = [x for x in v if x is not None]
        return str(median(known)) if known else "-"

    return f"{one(cold)}/{one(warm)}"


def rows(label: str, result_dir: Path) -> list[str]:
    doc = json.loads((result_dir / "results.json").read_text())
    load = (result_dir / "host-loadavg.txt").read_text().split()
    # "before l1 l5 l15 ... after l1 l5 l15 ..."
    load_text = f"{load[1]}/{load[load.index('after') + 1]}"
    closure = doc["closure"]
    settle = doc.get("peer_settle_ms", {})
    out = []
    order = ["direct", "none", "half", "full", "frozen"]
    for arm in sorted(
        doc["arms"], key=lambda a: order.index(a) if a in order else len(order)
    ):
        r = doc["arms"][arm]
        cold, warm = r["cold_runs"], r["warm_runs"]
        out.append(
            "| "
            + " | ".join(
                [
                    label,
                    f"{closure['attr']} ({closure['paths_fetched']})",
                    arm,
                    str(r["cold_median_ms"]),
                    str(r["warm_median_ms"]),
                    f"{r['cold_vs_direct_pct']}%/{r['warm_vs_direct_pct']}%",
                    fmt_pair(
                        [peer_nars(x) for x in cold], [peer_nars(x) for x in warm]
                    ),
                    fmt_pair(
                        [x["journal"]["consumer"]["narinfo_from_lan"] for x in cold],
                        [x["journal"]["consumer"]["narinfo_from_lan"] for x in warm],
                    ),
                    fmt_pair(
                        [cpu(x, "peer") for x in cold], [cpu(x, "peer") for x in warm]
                    ),
                    fmt_pair(
                        [cpu(x, "consumer") for x in cold],
                        [cpu(x, "consumer") for x in warm],
                    ),
                    str(settle.get(arm, "-")),
                    load_text,
                ]
            )
            + " |"
        )
    return out


def pct(values: list[int], p: int) -> str:
    if not values:
        return "-"
    ordered = sorted(values)
    return str(ordered[(len(ordered) - 1) * p // 100])


def journal_dir(result_dir: Path) -> Path:
    if (result_dir / "consumer-nix-p2p.log").exists():
        return result_dir
    return Path((result_dir / "out-path.txt").read_text().strip())


def journal_row(label: str, result_dir: Path) -> str:
    logs = journal_dir(result_dir)
    consumer = (logs / "consumer-nix-p2p.log").read_text(errors="replace")
    peer = (logs / "peer-nix-p2p.log").read_text(errors="replace")
    race = re.findall(r"NARINFO-RACE .*?elapsed_ms=(\d+) .*?from_lan=(\w+)", consumer)
    lan = [int(ms) for ms, from_lan in race if from_lan == "true"]
    upstream = [int(ms) for ms, from_lan in race if from_lan == "false"]
    pushed = [
        int(b) for b in re.findall(r"LAN holdings full set pushed .*?bytes=(\d+)", peer)
    ]
    batches = re.findall(
        r"background admission of new store paths total=(\d+).*?elapsed_ms=(\d+)", peer
    )
    built = re.findall(r"LAN store index built paths=(\d+) .*?elapsed_ms=(\d+)", peer)
    attr = json.loads((result_dir / "results.json").read_text())["closure"]["attr"]
    return "| " + " | ".join([
        label, attr,
        f"{len(lan)}: {pct(lan, 50)}/{pct(lan, 90)}",
        f"{len(upstream)}: {pct(upstream, 50)}",
        f"{len(pushed)} / {sum(pushed)}",
        f"{len(batches)} / {sum(int(t) for t, _ in batches)} paths / {sum(int(ms) for _, ms in batches)} ms",
        f"{built[0][0]} paths in {built[0][1]} ms" if built else "-",
    ]) + " |"  # fmt: skip


def main(argv: list[str]) -> int:
    if not argv:
        print(__doc__, file=sys.stderr)
        return 2
    if argv[0] == "--journal":
        print(
            "| run | closure | LAN narinfos: p50/p90 ms | upstream narinfos: p50 ms "
            "| peer holdings full sets / bytes | peer background admission batches "
            "| peer store index |"
        )
        print("|" + "---|" * 7)
        for spec in argv[1:]:
            label, _, path = spec.partition("=")
            print(journal_row(label, Path(path)))
        return 0
    print(
        "| run | closure (fetched) | arm | cold ms | warm ms | vs direct c/w | peer NARs c/w "
        "| LAN narinfos c/w | peer CPU ms c/w | consumer CPU ms c/w | peer settle ms "
        "| host load 1m before/after |"
    )
    print("|" + "---|" * 12)
    for spec in argv:
        label, _, path = spec.partition("=")
        for row in rows(label, Path(path)):
            print(row)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
