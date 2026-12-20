"""Validate the bounded examples and retain Alloy counterexamples for review."""

import json
from pathlib import Path
import shutil
import subprocess
import tempfile

CHECKS = {
    "Only404",
    "OriginWins",
    "FailClosed",
    "NoCustomPublication",
    "ConfinedDisclosure",
    "Reserve",
}
EXAMPLES = {"CustomWorks", "PublicWorks", "SharedByTwo", "Sybil", "SmallProvider"}
OUT = Path("artifacts/alloy")


def run(root, case, model, expected):
    source = root / "policy.als"
    source.write_text(model)
    directory = root / case
    print(case, flush=True)
    subprocess.run(
        ["alloy6", "exec", "-c", "*", "-t", "json", "-o", directory, source], check=True
    )
    commands = json.loads((directory / "receipt.json").read_text())["commands"]
    if set(commands) != CHECKS | EXAMPLES:
        raise SystemExit("Unexpected Alloy command inventory")
    for name, result in commands.items():
        kind = "check" if name in CHECKS else "run"
        scope = "for 4"
        if name in {"Reserve", "Sybil", "SharedByTwo"}:
            scope += " but exactly 4 Block, exactly 2 Peer"
        if name == "SmallProvider":
            scope += " but exactly 1 Block, exactly 1 Peer"
        if (
            result["type"] != kind
            or not result["source"].endswith(scope)
            or result["overall"] != 4
        ):
            raise SystemExit(f"Review scope or command type for {name}")
        solution = directory / f"{name}-solution-0.json"
        if bool(result.get("solution")) != solution.is_file():
            raise SystemExit(f"Missing or inconsistent witness for {name}")
        if solution.is_file():
            shutil.copyfile(solution, OUT / f"{case}-{name}.json")
    sat = {name for name, result in commands.items() if result.get("solution")}
    if sat != EXAMPLES | expected:
        raise SystemExit(f"{case}: unexpected satisfiable commands {sorted(sat)}")


def main():
    model = Path("security/alloy/policy.als").read_text()
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        run(
            root,
            "weak-origin",
            model.replace("r.result = NotFound", "r.result in NotFound + Timeout"),
            {"Only404", "FailClosed"},
        )
        run(
            root,
            "weak-cap",
            model.replace("#(holder.p) <= 2", "#(holder.p) <= 4"),
            {"Reserve"},
        )
        run(root, "policy", model, set())


if __name__ == "__main__":
    main()
