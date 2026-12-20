"""Verify every workspace library proof and print only compact, validated results."""

import argparse
import json
from pathlib import Path
import re
import subprocess
import time
import tomllib
import unittest


PROOF = re.compile(r"^\s*#\[\s*kani\s*::\s*proof\s*\]", re.M)
FUNCTION = re.compile(r"(?:\s*#\[[^\]]+\])*\s*fn\s+(\w+)\s*\(")
CHECKING = re.compile(r"Checking harness (?:\w+::)*(\w+)\.\.\.")
COMPLETE = re.compile(
    r"Complete - (\d+) successfully verified harness(?:es)?, (\d+) failures?, (\d+) total\."
)


def declarations(source):
    for marker in PROOF.finditer(source):
        function = FUNCTION.match(source, marker.end())
        if not function:
            raise ValueError("unrecognized Kani proof declaration")
        yield function[1]


def inventory():
    workspace = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]
    packages = {}
    for member in workspace["members"]:
        root = Path(member)
        package = tomllib.loads((root / "Cargo.toml").read_text())["package"]["name"]
        names = [
            name
            for path in (root / "src").rglob("*.rs")
            for name in declarations(path.read_text())
        ]
        if len(set(names)) != len(names):
            raise ValueError(f"{package} has duplicate Kani function names")
        if names:
            packages[package] = set(names)
    if not packages:
        raise ValueError("no Kani proofs discovered")
    return packages


def verified(lines, expected):
    """Match serial Kani 0.68 output, including its independent final totals."""
    passed = set()
    pending = None
    complete = False
    for line in lines:
        line = line.strip()
        if match := CHECKING.fullmatch(line):
            if pending or complete or match[1] in passed or match[1] not in expected:
                raise ValueError(f"unexpected harness sequence at {match[1]}")
            pending = match[1]
        elif line.startswith("VERIFICATION:"):
            if not pending or line != "VERIFICATION:- SUCCESSFUL":
                raise ValueError(f"verification failed or incomplete for {pending}")
            passed.add(pending)
            pending = None
        elif match := COMPLETE.fullmatch(line):
            if complete or tuple(map(int, match.groups())) != (
                len(passed),
                0,
                len(passed),
            ):
                raise ValueError("inconsistent Kani totals")
            complete = True
    if missing := expected - passed:
        raise ValueError(f"{len(missing)} missing proofs including {min(missing)}")
    if not complete:
        raise ValueError("missing Kani completion summary")


def run():
    report = {}
    packages = inventory()
    for package in sorted(packages, key=lambda p: (p != "peer-fabric", p)):
        expected = packages[package]
        started = time.monotonic()
        entry = report[package] = {"expected": len(expected), "status": "incomplete"}
        path = Path("kani-summary.json")
        path.write_text(json.dumps(report, indent=2))
        print(f"{package} checking {len(expected)} harnesses", flush=True)
        with subprocess.Popen(
            ["just", "kani", package],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            encoding="utf-8",
            errors="replace",
        ) as process:
            try:
                verified(process.stdout, expected)
                if process.wait():
                    raise ValueError("just kani failed despite verification output")
                entry["status"] = "passed"
            except ValueError as error:
                entry.update(status="failed", reason=str(error))
                # Continue draining the compiler output without retaining private paths or inputs.
                for _ in process.stdout:
                    pass
            entry.update(
                seconds=round(time.monotonic() - started, 2), exit_code=process.wait()
            )
        path.write_text(json.dumps(report, indent=2))
        print(package, entry, flush=True)
        if entry["status"] != "passed":
            return 1
    print(
        f"Verified {sum(map(len, packages.values()))} proofs across {len(packages)} packages"
    )
    return 0


class Checks(unittest.TestCase):
    def test_inventory(self):
        names = declarations("#[kani::proof]\n#[kani::unwind(6)]\nfn sample() {}")
        self.assertEqual(list(names), ["sample"])
        with self.assertRaises(ValueError):
            list(declarations("#[kani::proof]\n"))

    def test_compact_summary(self):
        first = ["Checking harness module::a...", "VERIFICATION:- SUCCESSFUL"]
        second = ["Checking harness b...", "VERIFICATION:- SUCCESSFUL"]
        totals = ["Complete - 2 successfully verified harnesses, 0 failures, 2 total."]
        expected = {"a", "b"}
        verified(first + second + totals, expected)
        for invalid in (
            first
            + ["Complete - 1 successfully verified harness, 0 failures, 1 total."],
            first + first + totals,
            first + second,
            first + second + totals + totals,
            first + [second[0], "VERIFICATION:- FAILED"] + totals,
        ):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                verified(invalid, expected)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        unittest.main(argv=[__file__])
    raise SystemExit(run())
