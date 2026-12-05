#!/usr/bin/env python3
"""Every e2e scenario the harness registers runs as exactly one CI job.

CI enumerates e2e scenarios explicitly, one job per scenario, so a scenario
added to `SCENARIOS` in scripts/e2e_harness.py but not to the CI files would
silently never run. This guard fails when a CI file misses a registered
scenario, names one the harness does not know, or lists one twice.

A CI file names a scenario in a `SCENARIO` (GitLab) or `scenario` (GitHub)
key: either a job-level variable, or a list under a parallel matrix. Nothing
else in the YAML is read.

`--self-test` proves the comparison bites on a missing, unknown and duplicate
name, without reading any file.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parent.parent
HARNESS = REPO / "scripts" / "e2e_harness.py"
CI_FILES = (
    (REPO / ".gitlab-ci.yml", "SCENARIO"),
    (REPO / ".github" / "workflows" / "ci.yml", "scenario"),
)


def coverage_problems(registered: list[str], listed: list[str]) -> list[str]:
    """Pure core: what is wrong with `listed` (CI) against `registered` (harness)."""
    problems = []
    for name in sorted(set(registered) - set(listed)):
        problems.append(f"registered scenario has no CI job: {name}")
    for name in sorted(set(listed) - set(registered)):
        problems.append(f"CI names an unknown scenario: {name}")
    for name in sorted({n for n in listed if listed.count(n) > 1}):
        problems.append(f"CI runs a scenario more than once: {name}")
    return problems


def _values(node, key: str) -> list[str]:
    """Scenario names under `key` in one job's variables/env and matrix entries."""
    if isinstance(node, str):
        return [node]
    if isinstance(node, list):
        return [str(v) for v in node]
    raise SystemExit(
        f"check-ci-scenarios: {key} must be a string or list, got {node!r}"
    )


def ci_scenarios(document: dict, key: str) -> list[str]:
    """Every scenario name a parsed CI document assigns to `key`. GitLab jobs are
    top-level keys; GitHub nests them under `jobs`."""
    jobs = document.get("jobs")
    names: list[str] = []
    for job in (jobs if isinstance(jobs, dict) else document).values():
        if not isinstance(job, dict):
            continue
        for env_key in ("variables", "env"):
            env = job.get(env_key) or {}
            if isinstance(env, dict) and key in env:
                names += _values(env[key], key)
        matrices = list((job.get("parallel") or {}).get("matrix") or [])
        matrices.append((job.get("strategy") or {}).get("matrix") or {})
        for entry in matrices:
            if isinstance(entry, dict) and key in entry:
                names += _values(entry[key], key)
    return names


def registered_scenarios() -> list[str]:
    result = subprocess.run(
        [sys.executable, str(HARNESS), "--list"],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise SystemExit(
            f"check-ci-scenarios: {HARNESS.name} --list failed "
            f"({result.returncode}): {result.stderr.strip()}"
        )
    names = result.stdout.split()
    if not names:
        raise SystemExit("check-ci-scenarios: the harness listed no scenarios")
    return names


def self_test() -> int:
    registered = ["a", "b", "c"]
    assert coverage_problems(registered, ["a", "b", "c"]) == []
    assert coverage_problems(registered, ["a", "b"]) == [
        "registered scenario has no CI job: c"
    ]
    assert coverage_problems(registered, ["a", "b", "c", "d"]) == [
        "CI names an unknown scenario: d"
    ]
    assert coverage_problems(registered, ["a", "b", "c", "a"]) == [
        "CI runs a scenario more than once: a"
    ]
    document = {
        "stages": ["x"],
        "e2e": {"parallel": {"matrix": [{"SCENARIO": ["a", "b"]}]}},
        "manual": {"variables": {"SCENARIO": "c"}},
    }
    assert sorted(ci_scenarios(document, "SCENARIO")) == ["a", "b", "c"]
    github = {
        "on": {"push": None},
        "jobs": {
            "e2e": {"strategy": {"matrix": {"scenario": ["a", "b"]}}},
            "manual": {"env": {"scenario": "c"}},
        },
    }
    assert sorted(ci_scenarios(github, "scenario")) == ["a", "b", "c"]
    print("check-ci-scenarios: self-test passed (missing, unknown, duplicate bite)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    if parser.parse_args().self_test:
        return self_test()

    registered = registered_scenarios()
    failed = False
    for path, key in CI_FILES:
        document = yaml.safe_load(path.read_text())
        problems = coverage_problems(registered, ci_scenarios(document, key))
        for problem in problems:
            print(f"{path.relative_to(REPO)}: {problem}", file=sys.stderr)
        failed = failed or bool(problems)
    if failed:
        return 1
    print(
        f"check-ci-scenarios: all {len(registered)} scenarios run once in each CI file"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
