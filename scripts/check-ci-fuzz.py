#!/usr/bin/env python3
"""Every fuzz target and property-test crate runs as exactly one GitLab CI job.

CI runs the BROAD testing tier one job per unit, so independent units fan out
over the runners instead of queueing inside one job (TASK-296):

* `FUZZ_PROPTEST`: the structured proptest fuzz targets, registered in
  scripts/fuzz_proptest.sh (`--list`);
* `FUZZ_TARGET`: the coverage-guided cargo-fuzz targets, the `[[bin]]` entries
  of fuzz/Cargo.toml;
* `PROP_CRATE`: the crates whose `prop_*` property tests `just prop` explores
  at a free seed (`just prop-crates`).

A unit added to a registry but not to .gitlab-ci.yml would silently never run
in CI, and a unit listed twice would run twice. This guard fails on a missing,
unknown or duplicated name. A CI file names a unit in a job-level variable or
a list under a parallel matrix, as in scripts/check-ci-scenarios.py, whose
document walk this reuses.

`--self-test` proves the comparison bites on a missing, unknown and duplicate
name, without reading any file.
"""

from __future__ import annotations

import argparse
import importlib.util
import subprocess
import sys
import tomllib
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parent.parent
GITLAB_CI = REPO / ".gitlab-ci.yml"


def _load_scenarios_module():
    spec = importlib.util.spec_from_file_location(
        "check_ci_scenarios", REPO / "scripts" / "check-ci-scenarios.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ci_values = _load_scenarios_module().ci_scenarios


def coverage_problems(kind: str, registered: list[str], listed: list[str]) -> list[str]:
    """Pure core: what is wrong with `listed` (CI) against `registered`."""
    problems = []
    for name in sorted(set(registered) - set(listed)):
        problems.append(f"registered {kind} has no CI job: {name}")
    for name in sorted(set(listed) - set(registered)):
        problems.append(f"CI names an unknown {kind}: {name}")
    for name in sorted({n for n in listed if listed.count(n) > 1}):
        problems.append(f"CI runs a {kind} more than once: {name}")
    return problems


def _lines(command: list[str]) -> list[str]:
    result = subprocess.run(
        command, cwd=REPO, capture_output=True, text=True, check=False
    )
    if result.returncode != 0:
        raise SystemExit(
            f"check-ci-fuzz: {' '.join(command)} failed ({result.returncode}): "
            f"{result.stderr.strip()}"
        )
    names = result.stdout.split()
    if not names:
        raise SystemExit(f"check-ci-fuzz: {' '.join(command)} listed nothing")
    return names


def libfuzzer_targets() -> list[str]:
    manifest = tomllib.loads((REPO / "fuzz" / "Cargo.toml").read_text())
    names = [binary["name"] for binary in manifest.get("bin", [])]
    if not names:
        raise SystemExit("check-ci-fuzz: fuzz/Cargo.toml declares no [[bin]] target")
    return names


def registries() -> list[tuple[str, str, list[str]]]:
    return [
        (
            "FUZZ_PROPTEST",
            "proptest fuzz target",
            _lines(["bash", "scripts/fuzz_proptest.sh", "--list"]),
        ),
        ("FUZZ_TARGET", "cargo-fuzz target", libfuzzer_targets()),
        ("PROP_CRATE", "property-test crate", _lines(["just", "prop-crates"])),
    ]


def self_test() -> int:
    registered = ["a", "b", "c"]
    assert coverage_problems("t", registered, ["a", "b", "c"]) == []
    assert coverage_problems("t", registered, ["a", "b"]) == [
        "registered t has no CI job: c"
    ]
    assert coverage_problems("t", registered, ["a", "b", "c", "d"]) == [
        "CI names an unknown t: d"
    ]
    assert coverage_problems("t", registered, ["a", "b", "c", "a"]) == [
        "CI runs a t more than once: a"
    ]
    document = {
        "stages": ["x"],
        "fuzz": {"parallel": {"matrix": [{"FUZZ_TARGET": ["a", "b"]}]}},
        "one": {"variables": {"FUZZ_TARGET": "c"}},
    }
    assert sorted(ci_values(document, "FUZZ_TARGET")) == ["a", "b", "c"]
    print("check-ci-fuzz: self-test passed (missing, unknown, duplicate bite)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    if parser.parse_args().self_test:
        return self_test()

    document = yaml.safe_load(GITLAB_CI.read_text())
    failed = False
    total = 0
    for key, kind, registered in registries():
        total += len(registered)
        for problem in coverage_problems(kind, registered, ci_values(document, key)):
            print(f"{GITLAB_CI.relative_to(REPO)}: {problem}", file=sys.stderr)
            failed = True
    if failed:
        return 1
    print(f"check-ci-fuzz: all {total} fuzz/property units run once in .gitlab-ci.yml")
    return 0


if __name__ == "__main__":
    sys.exit(main())
