#!/usr/bin/env python3
"""Unit tests for live_overhead.py's private-store handling: which store-dir
entries may reach `--delete --ignore-liveness`, and how the store URI is built.

pytest-compatible (plain `test_*` functions, no fixtures required), but also
runnable directly with the dev-shell python, which has no test framework:

    python3 scripts/test_live_overhead.py
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))

import live_overhead as lo  # noqa: E402


def _fake_store() -> Path:
    root = Path(tempfile.mkdtemp(prefix="live-overhead-test-"))
    d = root / "store-p2p" / "nix" / "store"
    d.mkdir(parents=True)
    return root


def test_store_entries_passes_only_well_formed_store_paths() -> None:
    root = _fake_store()
    try:
        d = root / "store-p2p" / "nix" / "store"
        keep = "0m2gm7z1s0lwv4ppj3p6fzp2x2f0xdyx-hello-2.12.1"
        (d / keep).mkdir()
        # Not store paths: the lock file beside an entry, the links dir, temp dirs.
        (d / (keep + ".lock")).touch()
        (d / ".links").mkdir()
        (d / ".tmp-1234-7a8b").mkdir()
        # Malformed names: no hash, short hash, hash without a name part.
        (d / "hello-2.12.1").mkdir()
        (d / "0m2g-hello-2.12.1").mkdir()
        (d / "0m2gm7z1s0lwv4ppj3p6fzp2x2f0xdyx").mkdir()
        assert lo.store_entries(root / "store-p2p") == [keep]
        # The delete list is built from the filtered entries alone.
        assert [f"/nix/store/{e}" for e in lo.store_entries(root / "store-p2p")] == [
            f"/nix/store/{keep}"
        ]
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_store_entries_missing_store() -> None:
    root = _fake_store()
    try:
        assert lo.store_entries(root / "store-p2p" / "nonexistent") == []
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_private_store_is_absolute_and_inside_resolved_workdir() -> None:
    # A relative workdir must yield an absolute store dir, not a relative URI.
    root = _fake_store()
    try:
        cwd = Path.cwd()
        os.chdir(root)
        store = lo.private_store("rel", "direct")
        assert store.is_absolute()
        assert store == root.resolve() / "rel" / "store-direct"
        os.chdir(cwd)
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_private_store_refuses_symlinked_store_dir() -> None:
    # A symlinked store-<arm> would redirect --delete into another store.
    root = _fake_store()
    try:
        shutil.rmtree(root / "store-p2p")
        other = root / "other-store"
        other.mkdir()
        (root / "store-p2p").symlink_to(other)
        try:
            lo.private_store(str(root), "p2p")
        except SystemExit as e:
            assert "symlink" in str(e)
        else:
            raise AssertionError("symlinked store-<arm> must be refused")
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_store_uri_is_explicit_local_root() -> None:
    assert lo.store_uri(Path("/abs/work/store-p2p")) == "local?root=/abs/work/store-p2p"


if __name__ == "__main__":
    failed = 0
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            try:
                fn()
            except Exception as e:  # noqa: BLE001 - plain runner reports all failures
                failed += 1
                print(f"FAIL {name}: {e}")
            else:
                print(f"ok   {name}")
    print(
        f"{len([n for n in globals() if n.startswith('test_')])} tests, {failed} failed"
    )
    sys.exit(1 if failed else 0)
