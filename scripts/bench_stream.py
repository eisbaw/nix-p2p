"""Compare the same bounded producer on two committed revisions, on one runner."""

import os
import resource
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def build(root: Path, rev: str) -> Path:
    tree = root / rev
    tree.mkdir()
    with subprocess.Popen(["git", "archive", rev], stdout=subprocess.PIPE) as archive:
        subprocess.run(["tar", "-x", "-C", tree], stdin=archive.stdout, check=True)
        if archive.wait():
            raise RuntimeError(f"cannot export {rev}")
    example = Path("proc-supervisor/examples/stream_sample.rs")
    (tree / example).parent.mkdir(exist_ok=True)
    shutil.copyfile(example, tree / example)
    target = tree / "target"
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--target-dir",
            target,
            "-p",
            "proc-supervisor",
            "--example",
            "stream_sample",
        ],
        cwd=tree,
        check=True,
    )
    return target / "release/examples/stream_sample"


def cpu_seconds() -> float:
    # Each invocation runs exactly one sample including its producer.
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def main() -> None:
    base = os.environ.get("STREAM_BASE", "6f34981f01d4d3a9318f5a3e915302d2ae4d30b1")
    if len(base) != 40 or any(c not in "0123456789abcdef" for c in base):
        raise ValueError("STREAM_BASE must be a full lowercase commit SHA")
    subprocess.run(["git", "merge-base", "--is-ancestor", base, "HEAD"], check=True)
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if base == head:
        raise ValueError("two different revisions required")
    with tempfile.TemporaryDirectory(prefix="stream-bench-") as directory:
        binaries = [build(Path(directory), rev) for rev in (base, head)]
        for mode, unit in (("ready", "MiB/s"), ("idle", "% of one core")):
            samples: list[list[float]] = [[], []]
            for i in range(4):
                for arm in (0, 1) if i % 2 == 0 else (1, 0):
                    before = cpu_seconds()
                    start = time.monotonic()
                    size = int(
                        subprocess.check_output([binaries[arm], mode], timeout=60)
                    )
                    elapsed = time.monotonic() - start
                    cpu = cpu_seconds() - before
                    value = (
                        size / (1024**2) / elapsed
                        if mode == "ready"
                        else cpu * 100 / elapsed
                    )
                    samples[arm].append(value)
            for rev, values in zip((base, head), samples, strict=True):
                print(
                    f"{mode} {rev} median {statistics.median(values):.3f} {unit} samples {values}",
                    flush=True,
                )


if __name__ == "__main__":
    main()
