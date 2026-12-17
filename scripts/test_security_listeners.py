"""Loopback-only regressions. Run in nix develop after cargo build --bins."""

import os
import re
import resource
import socket
import subprocess
import tempfile
import time
import unittest
from contextlib import ExitStack, contextmanager
from pathlib import Path


@contextmanager
def listener(binary, *flags):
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
                    "http://127.0.0.1:1",
                    *flags,
                ],
                cwd=work,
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


def check_health(address, path):
    with socket.create_connection(address, timeout=3) as client:
        client.sendall(
            f"GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".encode()
        )
        with client.makefile("rb") as response:
            status = response.readline()
            if b" 200 " not in status:
                raise AssertionError(status)


class SecurityListeners(unittest.TestCase):
    @unittest.skipUnless(
        hasattr(resource, "prlimit"), "requires Linux child descriptor limits"
    )
    def test_security_sec15_accept_recovers_after_descriptor_pressure(self):
        with listener("daemon-libp2p", "--no-narinfo-cache") as (process, address, log):
            check_health(address, "/nix-cache-info")
            # Only the disposable child gets a lower soft limit.
            limits = resource.prlimit(process.pid, resource.RLIMIT_NOFILE)
            resource.prlimit(process.pid, resource.RLIMIT_NOFILE, (64, limits[1]))
            with ExitStack() as held:
                for _ in range(80):
                    try:
                        held.enter_context(socket.create_connection(address, timeout=1))
                    except (ConnectionRefusedError, TimeoutError):
                        break
                try:
                    process.wait(timeout=0.5)
                except subprocess.TimeoutExpired:
                    resource.prlimit(process.pid, resource.RLIMIT_NOFILE, limits)
            self.assertIsNone(process.poll(), log.read_text())
            check_health(address, "/nix-cache-info")

    def test_security_sec18_incomplete_header_releases_fixture_worker(self):
        with listener("testproxy") as (_, address, _log):
            check_health(address, "/__testproxy/stats")
            with socket.create_connection(address, timeout=3) as stalled:
                stalled.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
                stalled.settimeout(35)
                try:
                    reply = stalled.recv(1024)
                except ConnectionResetError:
                    reply = b""
                except TimeoutError:
                    self.fail(
                        "fixture still waiting for an incomplete header after 35 seconds"
                    )
                self.assertTrue(not reply or b" 408 " in reply, reply)
            check_health(address, "/__testproxy/stats")


if __name__ == "__main__":
    unittest.main()
