"""Render the reviewed abstract architecture and compare Threagile risk counts."""

import json
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from copy import deepcopy
from pathlib import Path

import yaml

MODEL = Path("security/threat-model")
OUTPUT = Path("artifacts/threat-model")
IMAGE = "docker.io/threagile/threagile@sha256:abb9eccb111a2059c4876759a24245db02ad295b1608d3a4634ec250f38d9640"
# Each endpoint may only handle these data classes, in either direction.
SCOPES = {
    "client": "query authority custom private public",
    "daemon": "query authority custom private public advert envelope event",
    "store": "query private public",
    "logs": "event",
    "signer": "custom",
    "lan-peer": "query custom private public",
    "origin": "query authority public",
    "peer": "advert public",
    "dht": "advert",
    "relay": "envelope",
}


class Disclosure(ValueError):
    """The model contains an unapproved disclosure."""


def check(model):
    assets = model["technical_assets"]
    if {a["id"] for a in assets.values()} != SCOPES.keys() or len(assets) != len(
        SCOPES
    ):
        raise ValueError("unexpected technical asset")
    permitted = {key: set(tokens.split()) for key, tokens in SCOPES.items()}
    if {a["id"] for a in model["data_assets"].values()} != permitted["daemon"]:
        raise ValueError("unexpected data class")
    for asset in assets.values():
        scope = permitted[asset["id"]]
        for field in ("data_assets_processed", "data_assets_stored"):
            if not set(asset[field]) <= scope:
                raise Disclosure("storage or processing outside permitted scope")
        for link in asset["communication_links"].values():
            target = permitted[link["target"]]
            for field in ("data_assets_sent", "data_assets_received"):
                if not set(link[field]) <= (scope & target):
                    raise Disclosure("flow outside permitted scope")


def self_test(model):
    for fixture in ("invalid", "forbidden-send", "forbidden-receive"):
        candidate = deepcopy(model)
        discovery = candidate["technical_assets"]["Cache daemon"][
            "communication_links"
        ]["Public discovery"]
        if fixture == "invalid":
            del candidate["technical_assets"]["Public origin"]
            expected = ValueError
        else:
            field = (
                "data_assets_sent"
                if fixture == "forbidden-send"
                else "data_assets_received"
            )
            discovery[field] = ["custom"]
            expected = Disclosure
        try:
            check(candidate)
        except expected:
            continue
        raise RuntimeError("negative fixture accepted")

    before = {
        "category": "missing-hardening",
        "severity": "medium",
        "synthetic_id": "missing-hardening@client",
    }
    after = dict(before, synthetic_id="missing-hardening@daemon")
    if risk_counts([before]) == risk_counts([after]):
        raise RuntimeError("same-count risk replacement went undetected")


def diagram_model(model):
    # Keep free-form model text out of diagrams. Role IDs are policy constants.
    result = {
        "threagile_version": "1.0.0",
        "title": "Nix peer cache",
        "author": {"name": "Project maintainers"},
        "business_criticality": model["business_criticality"],
        "shared_runtimes": {},
        "tags_available": [],
    }
    for section in ("technical_assets", "data_assets", "trust_boundaries"):
        result[section] = {}
        for entry in model[section].values():
            item = deepcopy(entry)
            name = item["id"]
            if section == "trust_boundaries" and name not in {
                "host-zone",
                "lan-zone",
                "signer-zone",
                "origin-zone",
            }:
                raise ValueError("unexpected boundary")
            item["description"] = name
            for key in ("owner", "origin"):
                if key in item:
                    item[key] = "Operator"
            if "communication_links" in item:
                links = {}
                for link in item["communication_links"].values():
                    label = f"To {link['target']}"
                    if label in links:
                        raise ValueError("ambiguous link")
                    links[label] = dict(link, description=label)
                item["communication_links"] = links
            result[section][name] = item
    return result


def risk_counts(records):
    counts = Counter()
    for entry in records:
        category = entry["category"]
        severity = entry["severity"]
        if not re.fullmatch("[a-z0-9-]+", category) or severity not in {
            "low",
            "medium",
            "elevated",
            "high",
            "critical",
        }:
            raise ValueError("invalid risk summary")
        rule, *references = entry["synthetic_id"].split("@")
        allowed = (
            set(SCOPES)
            | set(SCOPES["daemon"].split())
            | {"host-zone", "lan-zone", "signer-zone", "origin-zone"}
        )
        for reference in references:
            source, separator, target = reference.partition(">to-")
            if source not in allowed or (separator and target not in allowed):
                raise ValueError("unexpected risk reference")
        if rule != category or not references:
            raise ValueError("unexpected risk identity")
        counts[f"{category}/{severity}@{'@'.join(references)}"] += 1
    return dict(sorted(counts.items()))


def render(model, work):
    # Only the synthetic model is mounted. No checkout, runner credentials or traffic captures.
    (work / "model.yaml").write_text(json.dumps(model))
    subprocess.run(
        [
            "podman",
            "run",
            "--rm",
            "--network=none",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--userns=keep-id:uid=1000,gid=1000",
            "--user",
            "1000:1000",
            "-v",
            f"{work}:/work",
            IMAGE,
            "-model",
            "/work/model.yaml",
            "-output",
            "/work",
            "-generate-report-pdf=false",
            "-generate-risks-excel=false",
            "-generate-tags-excel=false",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=240,
    )


def main():
    start = time.monotonic()
    if OUTPUT.exists():
        shutil.rmtree(OUTPUT)
    OUTPUT.mkdir(parents=True)
    stage = "model"
    try:
        model = yaml.safe_load((MODEL / "model.yaml").read_text())
        check(model)
        self_test(model)
        stage = "engine"
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp)
            render(diagram_model(model), work)
            stage = "report"
            actual = risk_counts(json.loads((work / "risks.json").read_text()))
            expected = json.loads((MODEL / "risk-counts.json").read_text())
            delta = {
                k: actual.get(k, 0) - expected.get(k, 0)
                for k in sorted(actual.keys() | expected.keys())
                if expected.get(k, 0) != actual.get(k, 0)
            }
            report = {"counts": actual, "changes": delta}
            (OUTPUT / "risk-diff.json").write_text(json.dumps(report, indent=2) + "\n")
            for name in ("data-flow-diagram.png", "data-asset-diagram.png"):
                shutil.copyfile(work / name, OUTPUT / name)
            stage = "risk-review"
            if delta:
                raise ValueError("risk changes require review")
        stage = "passed"
        return 0
    except (
        OSError,
        ValueError,
        TypeError,
        KeyError,
        AttributeError,
        yaml.YAMLError,
        subprocess.SubprocessError,
        RuntimeError,
    ):
        return 1
    finally:
        summary = f"Threagile stage={stage} runtime={time.monotonic() - start:.2f}s"
        print(summary)
        (OUTPUT / "summary.txt").write_text(summary + "\n")


if __name__ == "__main__":
    sys.exit(main())
