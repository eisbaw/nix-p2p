"""Loopback-only regressions. Run in nix develop after cargo build --bins."""

import os
import re
import resource
import selectors
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


@contextmanager
def listener(binary, *flags, upstream="http://127.0.0.1:1"):
    executable = (
        Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug" / binary
    )
    with tempfile.TemporaryDirectory() as work:
        log = Path(work) / "listener.log"
        with log.open("wb") as output:
            process = subprocess.Popen(
                [
                    executable,
                    "--listen",
                    "127.0.0.1:0",
                    "--upstream",
                    upstream,
                    *flags,
                ],
                cwd=work,
                env={k: v for k, v in os.environ.items() if k != "RUST_LOG"},
                stdout=output,
                stderr=subprocess.STDOUT,
            )
        try:
            deadline = time.monotonic() + 10
            while process.poll() is None and time.monotonic() < deadline:
                match = re.search(rb"listening on 127\.0\.0\.1:(\d+)", log.read_bytes())
                if match:
                    yield process, ("127.0.0.1", int(match[1])), log
                    return
                time.sleep(0.02)
            raise RuntimeError(log.read_text())
        finally:
            if process.poll() is None:
                process.kill()
            process.wait()


def wait_for_log(log, pattern):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        match = re.search(pattern, log.read_text())
        if match:
            return match
        time.sleep(0.02)
    raise AssertionError(f"missing {pattern!r} in {log.read_text()}")


def check_health(address, path):
    with socket.create_connection(address, timeout=3) as client:
        client.sendall(
            f"GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode()
        )
        with client.makefile("rb") as response:
            status = response.readline()
            if b" 200 " not in status:
                raise AssertionError(status)
            response.read()


class SecurityListeners(unittest.TestCase):
    def test_security_sec14_default_and_diagnostic_logs(self):
        complete = "1i2wdg3ps36qw4g0nkkl9kwd52grg5kkyb1dyrl56cy99938pgpg"
        aborted = "0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm"

        class Origin(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", "4")
                self.end_headers()
                self.wfile.write(b"ok" if aborted in self.path else b"okay")

            def log_message(self, *args):
                pass

        with (
            ThreadingHTTPServer(("127.0.0.1", 0), Origin) as server,
            ExitStack() as cleanup,
        ):
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            cleanup.callback(thread.join)
            cleanup.callback(server.shutdown)
            for diagnostics in (False, True):
                flags = ["--no-narinfo-cache"]
                if diagnostics:
                    flags.append("--diagnostics")
                with (
                    self.subTest(diagnostics=diagnostics),
                    listener(
                        "daemon-libp2p",
                        *flags,
                        upstream=f"http://127.0.0.1:{server.server_port}",
                    ) as (_, address, log),
                ):
                    for token, outcome in (
                        (complete, "substituted"),
                        (aborted, "substitution-aborted"),
                    ):
                        with socket.create_connection(address, timeout=5) as client:
                            client.sendall(
                                f"GET /nar/{token}.nar HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode()
                            )
                            try:
                                while client.recv(4096):
                                    pass
                            except ConnectionResetError:
                                if token == complete:
                                    raise
                        expected = token + ".nar" if diagnostics else "redacted"
                        wait_for_log(
                            log, rf"daemon: {outcome} path=/nar/{re.escape(expected)} "
                        )
                    output = log.read_text()
                    warning = "PRIVACY WARNING: opt-in diagnostics are ENABLED"
                    self.assertEqual(warning in output, diagnostics)
                    if not diagnostics:
                        self.assertNotIn(complete, output)
                        self.assertNotIn(aborted, output)

    def test_security_sec61_cache_warnings_hide_store_hashes(self):
        class Origin(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", "3")
                self.end_headers()
                self.wfile.write(b"bad")

            def log_message(self, *args):
                pass

        with (
            ThreadingHTTPServer(("127.0.0.1", 0), Origin) as server,
            ExitStack() as cleanup,
            tempfile.TemporaryDirectory() as cache,
        ):
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            cleanup.callback(thread.join)
            cleanup.callback(server.shutdown)
            with listener(
                "daemon-libp2p",
                "--narinfo-cache-dir",
                cache,
                upstream=f"http://127.0.0.1:{server.server_port}",
            ) as (_, address, log):
                check_health(address, "/nix-cache-info")
                for key, warning in (
                    ("a" * 32, "not cacheable"),
                    ("b" * 32, "discarding corrupt entry"),
                    ("c" * 32, "read"),
                ):
                    with self.subTest(warning=warning):
                        entry = Path(cache) / f"{key}.nic"
                        if warning == "discarding corrupt entry":
                            entry.write_bytes(b"corrupt")
                        elif warning == "read":
                            # A directory reliably makes read fail even as root.
                            entry.mkdir()
                        check_health(address, f"/{key}.narinfo")
                        wait_for_log(log, rf"narinfo-cache: .*{warning}")
                        if warning == "discarding corrupt entry":
                            self.assertFalse(entry.exists())
                        self.assertNotIn(key, log.read_text())
                check_health(address, "/nix-cache-info")

    @unittest.skipUnless(
        hasattr(resource, "prlimit"), "requires Linux child descriptor limits"
    )
    def test_security_sec15_accept_recovers_after_descriptor_pressure(self):
        with listener(
            "daemon-libp2p", "--no-narinfo-cache", "--status-listen", "127.0.0.1:0"
        ) as (process, address, log):
            port = wait_for_log(log, r"operator admin surface on 127\.0\.0\.1:(\d+)")[1]
            admin = ("127.0.0.1", int(port))
            check_health(address, "/nix-cache-info")
            check_health(admin, "/nix-p2p/status")
            # Only the disposable child gets a lower soft limit.
            limits = resource.prlimit(process.pid, resource.RLIMIT_NOFILE)
            child_fds = Path(f"/proc/{process.pid}/fd")
            limit = len(list(child_fds.iterdir())) + 24
            resource.prlimit(process.pid, resource.RLIMIT_NOFILE, (limit, limits[1]))
            with ExitStack() as held:
                for _ in range(40):
                    for endpoint in (address, admin):
                        held.enter_context(
                            socket.create_connection(endpoint, timeout=2)
                        )
                time.sleep(0.5)
                self.assertIsNone(process.poll(), log.read_text())
                self.assertEqual(len(list(child_fds.iterdir())), limit)
                resource.prlimit(process.pid, resource.RLIMIT_NOFILE, limits)
            self.assertIsNone(process.poll(), log.read_text())
            # A resumed accept loop first drains the stalled connections
            # queued by the kernel. They may briefly occupy all admin slots.
            deadline = time.monotonic() + 5
            while True:
                try:
                    check_health(address, "/nix-cache-info")
                    check_health(admin, "/nix-p2p/status")
                    break
                except (ConnectionError, AssertionError):
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(0.05)

    def test_security_sec18_incomplete_header_releases_fixture_worker(self):
        with (
            listener("testproxy") as (process, address, log),
            ExitStack() as held,
            selectors.DefaultSelector() as pending,
        ):
            check_health(address, "/__testproxy/stats")
            # Leave one worker idle and drip into the other 127. Idle timeouts
            # alone would release only the first worker, never the other 127.
            for index in range(128):
                stalled = held.enter_context(
                    socket.create_connection(address, timeout=3)
                )
                stalled.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Drip: ")
                pending.register(stalled, selectors.EVENT_READ, index)
            self.assertFalse(
                pending.select(0.5), "clients dropped before reaching capacity"
            )
            with socket.create_connection(address, timeout=3) as extra:
                try:
                    extra.sendall(b"GET / HTTP/1.1\r\n")
                    self.assertEqual(extra.recv(1), b"")
                except (BrokenPipeError, ConnectionResetError):
                    pass
            deadline = time.monotonic() + 35
            while pending.get_map() and time.monotonic() < deadline:
                for key, _ in pending.select(2):
                    try:
                        reply = key.fileobj.recv(1024)
                    except ConnectionResetError:
                        reply = b""
                    self.assertTrue(not reply or b" 408 " in reply, reply)
                    pending.unregister(key.fileobj)
                for key in list(pending.get_map().values()):
                    if key.data:
                        try:
                            key.fileobj.sendall(b"a")
                        except (BrokenPipeError, ConnectionResetError):
                            pending.unregister(key.fileobj)
            self.assertEqual(
                len(pending.get_map()), 0, "drips extended the absolute header deadline"
            )
            self.assertIsNone(process.poll(), log.read_text())
            check_health(address, "/__testproxy/stats")


if __name__ == "__main__":
    unittest.main()
