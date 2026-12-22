"""Validate measured VM samples and print per-phase medians as CSV."""

import csv
import json
import sys
from pathlib import Path
from statistics import median

CODECS = {
    "release": "lz4",
    "raw": "raw",
    "lz4-1": "lz4",
    "lz4-32": "lz4",
    "zstd-1": "zstd",
}


def measure(run, codec):
    peer = run["journal"]["peer"]
    counts = {k: peer["nar_served_" + k] for k in ("raw", "lz4", "zstd")}
    completed = sum(counts.values())
    exchange = peer["peer_exchange_bytes"]
    if exchange is None or (completed and exchange <= 0):
        raise ValueError(f"Missing peer bytes for {completed} completed NARs")
    usage = run["daemon_usage"]
    cpu = [usage[m]["daemon_cpu_ms"] for m in ("peer", "consumer")]
    if any(v is None or v < 0 for v in cpu):
        raise ValueError("Missing or reset daemon CPU counters")
    origin = run["upstream_gets"]
    return [
        run["ms"],
        *cpu,
        exchange,
        completed,
        counts[codec],
        origin["nar"],
        origin["nar_bytes_via_daemon"] + origin["nar_bytes_by_nix"],
    ]


def summarize(variant, results):
    expected = CODECS[variant]
    closure = results["closure"]
    if (closure["paths_fetched"], closure["fetched_nar_bytes"]) != (182, 628418880):
        raise ValueError("Workload changed from the v0.2.0 mpv comparison")
    for arm in ("direct", "full", "restarted"):
        for phase in ("cold", "warm"):
            runs = results["arms"][arm][phase + "_runs"]
            if len(runs) != 3:
                raise ValueError("Need three trials per arm")
            rows = [measure(run, expected) for run in runs]
            if arm != "direct" and median(row[5] for row in rows) < 91:
                raise ValueError(f"Insufficient {expected} coverage in {arm} {phase}")
            yield [variant, arm, phase, *map(median, zip(*rows, strict=True))]


if __name__ == "__main__":
    writer = csv.writer(sys.stdout)
    writer.writerow(
        "variant arm phase ms peer_cpu_ms consumer_cpu_ms peer_bytes completed target_codec upstream_gets upstream_bytes".split()
    )
    for arg in sys.argv[1:]:
        path = Path(arg)
        writer.writerows(summarize(path.parent.name, json.loads(path.read_text())))
