"""Score a resolved CodeQL disclosure matrix. Never copy raw database values."""
import csv
from itertools import product
from pathlib import Path
import sys

sources = {"lan_hash", "lan_path", "proven_hash"}
leaks = {"publish", "diagnostic", "queued_log", "trait_log", "async_log"}
safe = {"publish_verified", "safe_log"}


def score(rows):
    expected = set(product(sources, leaks | safe | {"independent_log"}))
    hits = set()
    for origin, destination, observed, channels in rows:
        if channels != "3":
            raise ValueError(f"expected three paired channel operations, got {int(channels)}")
        pair = origin, destination
        if pair not in expected or observed not in {"yes", "no"}:
            raise ValueError("unexpected CodeQL matrix row")
        expected.remove(pair)
        if observed == "yes":
            hits.add(pair)
    if expected:
        raise ValueError("incomplete CodeQL endpoint resolution")
    if ("proven_hash", "publish_verified") not in hits:
        raise ValueError("missing authorized positive control")
    private = {dest for origin, dest in hits if origin != "proven_hash"}
    for origin, dest in sorted(hits):
        print(f"observed={origin}->{dest}")
    for dest in sorted(leaks | safe):
        print(f"sink={dest} expected_private={dest in leaks} observed_private={dest in private}")
    print(f"missed={len(leaks - private)}/5 false_alarms={len(safe & private)}/2")
    print(f"independent_channel_alarm={'independent_log' in private}")
    intended = {("lan_hash", "publish"), ("proven_hash", "publish_verified")}
    intended.update(("lan_path", sink) for sink in leaks - {"publish"})
    print(f"missing_pairs={len(intended - hits)} unexpected_pairs={len(hits - intended)}")
    return hits == intended


if __name__ == "__main__":
    with Path(sys.argv[1]).open(newline="") as stream:
        reader = csv.reader(stream)
        if next(reader) != ["origin", "destination", "observed", "channels"]:
            raise ValueError("unexpected result schema")
        sys.exit(0 if score(reader) else 1)
