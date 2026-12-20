"""Fail closed on unavailable data, stale snapshots and advisory findings."""

import hashlib
import json
import re
import subprocess
import tempfile
import time
import tomllib
from datetime import UTC, date, datetime
from pathlib import Path

FIXTURE = "security/audit-fixture/Cargo.toml"
CONTROL = "RUSTSEC-2019-0024"
POLICY = Path("deny.toml")
REPORT = Path("artifacts/release-audit.json")


def validate_exceptions(ignores, today):
    for item in ignores:
        if not isinstance(item, dict) or not re.fullmatch(
            r"RUSTSEC-\d{4}-\d{4}", item.get("id", "")
        ):
            raise ValueError("Only individual RustSec IDs with expiry are allowed")
        reason = re.fullmatch(
            r"TASK-\d+ until (\d{4}-\d{2}-\d{2}) \S.+", item.get("reason", "")
        )
        if not reason or not 0 < (date.fromisoformat(reason[1]) - today).days <= 30:
            raise ValueError("Missing or expired exception, or expiry beyond 30 days")


def run(report, root):
    policy = POLICY.read_text()
    validate_exceptions(
        tomllib.loads(policy)["advisories"].get("ignore", []), datetime.now(UTC).date()
    )
    config = root / "deny.toml"
    db = root / "db"
    config.write_text(
        policy.replace("[advisories]", f'[advisories]\ndb-path = "{db}"', 1)
    )
    report["status"] = "database unavailable"
    subprocess.run(["cargo", "deny", "fetch", "-c", config, "db"], check=True)
    (repo,) = db.glob("advisory-db-*")
    revision, timestamp = subprocess.check_output(
        ["git", "-C", repo, "log", "-1", "--format=%H %ct"], text=True
    ).split()
    report.update(revision=revision, timestamp=int(timestamp))
    if not -3600 <= time.time() - int(timestamp) <= 14 * 86400:
        report["status"] = "stale or future database"
        raise SystemExit("Check RustSec freshness and runner clock")

    def scan(manifest):
        return subprocess.run(
            [
                "cargo",
                "deny",
                "--manifest-path",
                manifest,
                "--locked",
                "--color",
                "never",
                "check",
                "--disable-fetch",
                "-c",
                config,
                "advisories",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )

    report["status"] = "negative control failed"
    fixture = scan(FIXTURE)
    if (
        not fixture.returncode
        or f"ID: {CONTROL}" not in fixture.stdout
        or "error[vulnerability]" not in fixture.stdout
    ):
        print(fixture.stdout)
        raise SystemExit("Missing expected rejection of RustSec test advisory")
    report["rejected_control"] = CONTROL
    report["status"] = "audit failed"
    result = scan("Cargo.toml")
    print(result.stdout)
    report["ids"] = sorted(set(re.findall(r"ID: (RUSTSEC-\d{4}-\d{4})", result.stdout)))
    if result.returncode:
        raise SystemExit(result.returncode)
    report["status"] = "passed"


def main():
    start = time.monotonic()
    report = {"status": "invalid policy", "checked_at": datetime.now(UTC).isoformat()}
    try:
        for path in (POLICY, Path("Cargo.lock"), Path("flake.lock")):
            report[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            run(report, Path(tmp))
    finally:
        report["seconds"] = round(time.monotonic() - start)
        REPORT.parent.mkdir(exist_ok=True)
        REPORT.write_text(json.dumps(report, indent=2) + "\n")
        print(report)


if __name__ == "__main__":
    main()
