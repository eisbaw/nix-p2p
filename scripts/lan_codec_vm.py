"""Validate measured VM samples and print per-phase medians as CSV."""

import csv
import json
import sys
from pathlib import Path
from statistics import median

CODECS = {
    "release": "lz4",
    "lz4-128k": "lz4",
    "zstd-1-128k": "zstd",
    "raw": "raw",
    "lz4-1": "lz4",
    "lz4-32": "lz4",
    "zstd-1": "zstd",
    "zstd-1-head": "zstd",
}


def upstream_metrics(run):
    origin = run["upstream_gets"]
    total = origin["nar"]
    daemon = origin["nar_via_daemon"]
    direct_bytes = origin["nar_bytes_by_nix"]
    daemon_bytes = origin["nar_bytes_via_daemon"]
    if not 0 <= daemon <= total or min(direct_bytes, daemon_bytes) < 0:
        raise ValueError("Invalid upstream counters")
    return [
        total,
        direct_bytes + daemon_bytes,
        total - daemon,
        direct_bytes,
        daemon,
        daemon_bytes,
    ]


def matching_trials(last_cold, warm):
    """Count exact request multiset matches. Older VMs only recorded totals."""
    origin = last_cold["upstream_gets"]
    reference = origin.get("nix_paths_sha256")
    observed = [r["upstream_gets"].get("nix_paths_sha256") for r in warm]
    if origin["nar"] == origin["nar_via_daemon"] or not reference or not all(observed):
        return None
    return observed.count(reference)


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
    return [
        run["ms"],
        *cpu,
        exchange,
        completed,
        counts[codec],
        *upstream_metrics(run),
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
            matches = None
            if phase == "warm":
                matches = matching_trials(results["arms"][arm]["cold_runs"][-1], runs)
            yield [variant, arm, phase, *map(median, zip(*rows, strict=True)), matches]


if __name__ == "__main__":
    writer = csv.writer(sys.stdout)
    writer.writerow(
        "variant arm phase ms peer_cpu_ms consumer_cpu_ms peer_bytes completed target_codec upstream_gets upstream_bytes "
        "nix_gets nix_bytes daemon_gets daemon_bytes warm_nix_path_matches".split()
    )
    for arg in sys.argv[1:]:
        path = Path(arg)
        writer.writerows(summarize(path.parent.name, json.loads(path.read_text())))
