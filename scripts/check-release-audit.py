"""Guard against a silent change to GitLab's release pipeline selection."""

from datetime import date
from pathlib import Path

import yaml

from release_audit import validate_exceptions


def check_expiry():
    today = date(2026, 12, 1)
    item = {"id": "RUSTSEC-2000-0001", "reason": "TASK-1 until 2026-12-31 reviewed"}
    validate_exceptions([item], today)
    for reason in (
        "",
        "TASK-1 until 2026-12-01 expired",
        "TASK-1 until 2027-01-01 too long",
    ):
        try:
            validate_exceptions([{**item, "reason": reason}], today)
        except ValueError:
            continue
        raise SystemExit("Accepted invalid advisory exception")


def check():
    config = yaml.safe_load(Path(".gitlab-ci.yml").read_text())
    tag = "$CI_COMMIT_TAG"
    schedule = '$CI_PIPELINE_SOURCE == "schedule" && $SECURITY_SUITE == "advisories" && $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH'
    rules = [{"if": tag}, {"if": schedule}]
    workflow = config["workflow"]["rules"]
    job = config["release-audit"]
    if (
        workflow[:2] != list(reversed(rules))
        or job["rules"][:2] != rules
        or job.get("allow_failure", False)
        or job.get("when", "on_success") != "on_success"
        or job["script"]
        != ["nix develop -c just release-audit", "test -s artifacts/release-audit.json"]
    ):
        raise SystemExit("Required tag or scheduled audit is missing or optional")


if __name__ == "__main__":
    check_expiry()
    check()
