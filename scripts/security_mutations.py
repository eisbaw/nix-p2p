"""TASK-545: measure named production guard mutations against focused Rust tests."""

import argparse
import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path

# Guard -> source, test filter, critical mutation, additional scheduled mutation.
GUARDS = {
    "provenance": (
        "fabric-libp2p/src/lan.rs",
        "provenance_",
        "replace multiaddr_lan_provenance -> bool with true",
        "replace multiaddr_lan_provenance -> bool with false",
    ),
    "publication": (
        "daemon-core/src/public_allowlist.rs",
        "contains_content_key_matches_the_derived_key",
        "replace PublicNarAllowlist::contains_content_key -> bool with true",
        "replace PublicNarAllowlist::contains_content_key -> bool with false",
    ),
    "signature": (
        "daemon-core/src/public_allowlist.rs",
        "guard_bad_signature_bites",
        "delete ! in prove_public_with_output_limit",
        "replace != with == in prove_public_with_output_limit",
    ),
    "capacity": (
        "fabric-libp2p/src/nar.rs",
        "security_sec64_gate_replacement",
        "replace > with < in ServeGate::try_acquire_serve_count",
        "replace <impl Drop for ServeCountPermit>::drop with ()",
    ),
}
TOOLING = {
    ".gitlab-ci.yml",
    "Justfile",
    "flake.nix",
    "flake.lock",
    "scripts/security_mutations.py",
}
CATEGORIES = {
    "caught": "caught",
    "missed": "survived",
    "timeout": "timed_out",
    "unviable": "unbuildable",
}


def selected(base):
    if not base:
        return list(GUARDS)
    if not re.fullmatch("[0-9a-f]{40}", base):
        raise SystemExit("Expected the GitLab MR diff base SHA")
    changed = set(
        subprocess.check_output(
            ["git", "diff", "--no-renames", "--name-only", base, "HEAD"], text=True
        ).splitlines()
    )
    if "daemon-libp2p/src/lan_metadata.rs" in changed:
        changed.add("daemon-core/src/public_allowlist.rs")
    return [
        key
        for key, (path, *_) in GUARDS.items()
        if path in changed or changed & TOOLING
    ]


def check_results(out, wanted):
    results = {}
    for stem, category in CATEGORIES.items():
        for line in (out / f"{stem}.txt").read_text().splitlines():
            name = line.split(": ", 1)[1]
            if name in results or name not in wanted:
                raise ValueError(f"Unexpected or duplicate mutation in {stem}")
            results[name] = category
    if set(results) != set(wanted):
        raise ValueError("Missing security mutation, review the guard inventory")
    return results


def exercise(root, key, full, preview):
    source, test, critical, extra = GUARDS[key]
    wanted = [critical, extra] if full else [critical]
    pattern = "|".join(re.escape(name).replace(r"\ ", " ") for name in wanted)
    pattern = f": (?:{pattern})$"
    if key == "signature":
        # There are two negations. Only mutate the verified-signer check.
        lines = (root / source).read_text().splitlines()
        (line,) = [
            i
            for i, text in enumerate(lines, 1)
            if text.strip() == "if !signers.is_empty() {"
        ]
        pattern = rf":{line}:\d+: {critical}$"
        if full:
            pattern += f"|: {extra}$"
    args = [
        "cargo",
        "mutants",
        "--in-place",
        "--no-shuffle",
        "--colors",
        "never",
        "-p",
        source.split("/")[0],
        "-f",
        source,
        "-F",
        pattern,
    ]
    listed = subprocess.check_output([*args, "--list"], cwd=root, text=True)
    names = [line.split(": ", 1)[1] for line in listed.splitlines()]
    if sorted(names) != sorted(wanted):
        raise SystemExit(f"Review mutation inventory for {source}: {names}")
    if preview:
        return {name: "selected" for name in names}
    output = root / "reports" / key
    output.mkdir(parents=True)
    cmd = [
        *args,
        "-o",
        output,
        "--build-timeout",
        "900",
        "--timeout",
        "60",
        "-C=--lib",
        "-C=--locked",
        "--",
        test,
    ]
    run = subprocess.run(cmd, cwd=root)
    if not (output / "mutants.out" / "caught.txt").exists():
        raise SystemExit(
            f"cargo-mutants produced no results for {source}: {run.returncode}"
        )
    results = check_results(output / "mutants.out", wanted)
    if run.returncode not in (0, 2, 3) or (
        run.returncode and set(results.values()) == {"caught"}
    ):
        raise SystemExit(f"cargo-mutants failed for {source}: {run.returncode}")
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=["mr", "full", "list"])
    args = parser.parse_args()
    base = (
        os.environ.get("CI_MERGE_REQUEST_DIFF_BASE_SHA")
        if args.profile == "mr"
        else None
    )
    keys = selected(base) or list(GUARDS)
    start = time.monotonic()
    report = {"profile": args.profile, "results": {}}
    receipt = Path("artifacts/security-mutations.json")
    receipt.parent.mkdir(exist_ok=True)

    def save():
        report["seconds"] = round(time.monotonic() - start)
        receipt.write_text(json.dumps(report, indent=2) + "\n")

    try:
        # Keep mutated sources, build products and raw logs away from normal jobs.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(
                ["git", "checkout-index", "--all", f"--prefix={root}/"], check=True
            )
            os.environ["CARGO_TARGET_DIR"] = str(root / "target")
            for key in keys:
                report["running"] = key
                save()
                results = exercise(
                    root, key, args.profile != "mr", args.profile == "list"
                )
                report["results"][key] = results
                del report["running"]
                save()
                print(key, results, flush=True)
        if args.profile != "list" and any(
            result != "caught"
            for group in report["results"].values()
            for result in group.values()
        ):
            raise SystemExit("Security mutation escaped detection or was not testable")
        report["complete"] = True
    finally:
        save()


if __name__ == "__main__":
    main()
