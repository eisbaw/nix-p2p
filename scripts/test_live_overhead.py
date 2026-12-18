#!/usr/bin/env python3
"""Unit tests for live_overhead.py: private-store handling, CLI overrides,
ExecStart parsing, and empty journal windows.

pytest-compatible (plain `test_*` functions, no fixtures required), but also
runnable directly with the dev-shell python, which has no test framework:

    python3 scripts/test_live_overhead.py
"""

from __future__ import annotations

import contextlib
import io
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qsl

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


def test_sec37_nested_symlinks_never_reach_delete() -> None:
    for component in (
        "nix",
        "nix/store",
        "nix/store/.links",
        "nix/var",
        "nix/var/nix",
        "nix/var/nix/db",
        "nix/var/nix/db/db.sqlite",
        "nix/var/nix/temproots",
    ):
        with (
            tempfile.TemporaryDirectory() as work,
            tempfile.TemporaryDirectory() as other,
        ):
            store = Path(work) / "store-direct"
            link = store / component
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(other, target_is_directory=True)
            entries = store / "nix/store"
            entries.mkdir(parents=True, exist_ok=True)
            (entries / ("0" * 32 + "-sentinel")).mkdir()
            # Never run nix-store, including when the validation regresses.
            with (
                mock.patch.object(lo, "run_out") as command,
                mock.patch.object(lo.subprocess, "run") as process,
            ):
                try:
                    lo.realise_once(mock.Mock(workdir=work), "direct", "unused", "tag")
                except (SystemExit, ValueError):
                    pass
                else:
                    raise AssertionError(f"accepted nested link {component}")
                command.assert_not_called()
                process.assert_not_called()


def test_sec37_refuses_shared_benchmark_root() -> None:
    with tempfile.TemporaryDirectory() as work:
        Path(work).chmod(0o770)
        try:
            lo.private_store(work, "direct")
        except SystemExit as exc:
            assert "owned" in str(exc)
        else:
            raise AssertionError("group-writable benchmark root accepted")


def test_sec37_rejects_writable_nested_state() -> None:
    with tempfile.TemporaryDirectory() as work:
        state = Path(work) / "store-direct/nix/var"
        state.mkdir(parents=True)
        state.chmod(0o777)
        try:
            lo.private_store(work, "direct")
        except SystemExit as exc:
            assert "owned" in str(exc)
        else:
            raise AssertionError("writable nested state accepted")


def test_sec37_store_root_cannot_change_query_parameters() -> None:
    for name in ("work&root=/other", "work%2fother", "work+data", "work#fragment"):
        store = Path("/abs") / name / "store-direct"
        try:
            uri = lo.store_uri(store)
        except (SystemExit, ValueError):
            continue
        prefix, query = uri.split("?", 1)
        assert prefix == "local" and "#" not in query
        assert parse_qsl(query, strict_parsing=True) == [("root", str(store))], uri


def test_cli_overrides_bypass_deployed_in_narinfo_mode() -> None:
    root = Path(tempfile.mkdtemp(prefix="live-overhead-test-"))
    try:
        seen: list[object] = []

        def fail_deployed(_unit: str, *_args: object, **_kw: object) -> dict[str, str]:
            raise AssertionError(
                "deployed() must not be called when all overrides are given"
            )

        with (
            mock.patch.object(
                sys,
                "argv",
                [
                    "live_overhead.py",
                    "--workdir",
                    str(root),
                    "--daemon",
                    "http://127.0.0.1:9001",
                    "narinfo",
                    "--control-upstream",
                    "https://cache.nixos.org",
                    "--control-bin",
                    "/usr/bin/fake-daemon",
                ],
            ),
            mock.patch.object(lo, "deployed", side_effect=fail_deployed),
            mock.patch.object(lo, "cmd_narinfo", side_effect=seen.append),
        ):
            lo.main()
        assert len(seen) == 1
        ns = seen[0]
        assert ns.daemon == "http://127.0.0.1:9001"
        assert ns.control_upstream == "https://cache.nixos.org"
        assert ns.control_bin == "/usr/bin/fake-daemon"
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_cli_overrides_bypass_deployed_in_realise_mode() -> None:
    root = Path(tempfile.mkdtemp(prefix="live-overhead-test-"))
    try:
        seen: list[object] = []

        def fail_deployed(_unit: str, *_args: object, **_kw: object) -> dict[str, str]:
            raise AssertionError("deployed() must not be called when --daemon is given")

        with (
            mock.patch.object(
                sys,
                "argv",
                [
                    "live_overhead.py",
                    "--workdir",
                    str(root),
                    "--daemon",
                    "http://127.0.0.1:9002",
                    "realise",
                ],
            ),
            mock.patch.object(lo, "deployed", side_effect=fail_deployed),
            mock.patch.object(lo, "cmd_realise", side_effect=seen.append),
        ):
            lo.main()
        assert len(seen) == 1
        assert seen[0].daemon == "http://127.0.0.1:9002"
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_partial_cli_override_only_requires_missing_unit_fields() -> None:
    root = Path(tempfile.mkdtemp(prefix="live-overhead-test-"))
    try:
        seen: list[object] = []
        # ExecStart lacks --listen, but --daemon was supplied on the CLI.
        exec_start = "{ path=/bin/daemon ; argv[]=/bin/daemon --upstream=https://cache.nixos.org ; }\n"
        with (
            mock.patch.object(
                sys,
                "argv",
                [
                    "live_overhead.py",
                    "--workdir",
                    str(root),
                    "--daemon",
                    "http://127.0.0.1:9003",
                    "narinfo",
                ],
            ),
            mock.patch.object(lo, "run_out", return_value=exec_start),
            mock.patch.object(lo, "cmd_narinfo", side_effect=seen.append),
        ):
            lo.main()
        assert len(seen) == 1
        ns = seen[0]
        assert ns.daemon == "http://127.0.0.1:9003"
        assert ns.control_upstream == "https://cache.nixos.org"
        assert ns.control_bin == "/bin/daemon"
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_deployed_parses_opt_equals_value_and_mixed_flags() -> None:
    exec_start = (
        "{ path=/nix/store/x-daemon/bin/daemon ; "
        "argv[]=/nix/store/x-daemon/bin/daemon --no-narinfo-cache "
        "--listen=127.0.0.1:8080 --upstream=https://cache.nixos.org?a=1 ; }\n"
    )
    with mock.patch.object(lo, "run_out", return_value=exec_start):
        info = lo.deployed("nix-p2p-daemon")
    assert info == {
        "bin": "/nix/store/x-daemon/bin/daemon",
        "listen": "127.0.0.1:8080",
        "upstream": "https://cache.nixos.org?a=1",
    }

    mixed = (
        "{ path=/bin/d ; "
        "argv[]=/bin/d --listen 127.0.0.1:7070 --no-narinfo-cache --upstream=https://u.example ; }\n"
    )
    with mock.patch.object(lo, "run_out", return_value=mixed):
        info2 = lo.deployed("nix-p2p-daemon")
    assert info2 == {
        "bin": "/bin/d",
        "listen": "127.0.0.1:7070",
        "upstream": "https://u.example",
    }


def test_empty_journal_window_warns_and_returns_zero_counts() -> None:
    fake = subprocess.CompletedProcess(
        args=["journalctl"], returncode=0, stdout="-- No entries --\n", stderr=""
    )
    err = io.StringIO()
    out = io.StringIO()
    with (
        mock.patch.object(lo.subprocess, "run", return_value=fake),
        contextlib.redirect_stderr(err),
        contextlib.redirect_stdout(out),
    ):
        lines = lo.journal("nix-p2p-daemon", "-1h")
        assert lines == []
        assert "warning:" in err.getvalue().lower()
        assert lo.provenance(lines, "") == {
            "provider_found": 0,
            "peer_served": 0,
            "declined_busy": 0,
            "nix_404_retries": 0,
        }
        ns = mock.Mock(unit="nix-p2p-daemon", since="-1h", until=None)
        lo.cmd_hitrate(ns)
    assert "NAR fetches completed or aborted : 0" in out.getvalue()

    # A non-zero journalctl exit code must still abort.
    bad = subprocess.CompletedProcess(
        args=["journalctl"], returncode=1, stdout="", stderr="permission denied\n"
    )
    with mock.patch.object(lo.subprocess, "run", return_value=bad):
        try:
            lo.journal("nix-p2p-daemon", "-1h")
        except SystemExit as e:
            assert "rc=1" in str(e)
        else:
            raise AssertionError("non-zero journalctl exit must abort")


def test_provenance_counts_completed_peer_substitutions_only() -> None:
    lines = [
        "daemon: discovered 1 provider record(s) for abc via kad",
        "daemon: substituted path=/nar/0abc.nar source=peer:0123456789abcdef bytes=1024 duration_ms=12",
        "daemon: substituted path=/nar/1def.nar source=peer bytes=2048 duration_ms=15",
        "daemon: substituted path=/nar/2ghi.nar.zst source=http://127.0.0.1:8083 bytes=512 duration_ms=40",
        "daemon: substitution-aborted path=/nar/3jkl.nar source=peer:0123456789abcdef bytes=256 duration_ms=5 reason=truncated",
    ]
    assert lo.provenance(lines, "") == {
        "provider_found": 1,
        "peer_served": 2,
        "declined_busy": 0,
        "nix_404_retries": 0,
    }
    out = io.StringIO()
    with (
        mock.patch.object(lo, "journal", return_value=lines),
        contextlib.redirect_stdout(out),
    ):
        ns = mock.Mock(unit="nix-p2p-daemon", since="-1h", until=None)
        lo.cmd_hitrate(ns)
    text = out.getvalue()
    assert "NAR fetches completed or aborted : 4" in text
    assert "served by a peer (completed)      : 2" in text


if __name__ == "__main__":
    failed = 0
    for name, fn in sorted(globals().items()):
        if name.startswith("test_") and callable(fn):
            try:
                fn()
            except (Exception, SystemExit) as e:  # noqa: BLE001 - plain runner reports all failures
                failed += 1
                print(f"FAIL {name}: {e}")
            else:
                print(f"ok   {name}")
    print(
        f"{len([n for n in globals() if n.startswith('test_')])} tests, {failed} failed"
    )
    sys.exit(1 if failed else 0)
