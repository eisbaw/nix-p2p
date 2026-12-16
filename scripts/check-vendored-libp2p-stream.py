#!/usr/bin/env python3
"""Verify the vendored `libp2p-stream` tree against its PINNED upstream tarball.

`vendor/libp2p-stream` is security-relevant supply chain: it carries the local
per-CONNECTION serve-authorization deltas (the `ConnectionId` threading and
`open_stream_on_connection`). Its README.md records the provenance pin — the crates.io
tarball checksum and the upstream git commit — but until this guard, nothing re-derived
the tree from that pin: an accidental OR hostile edit to any NON-delta vendored file would
pass CI silently (the delta-specific unit tests only exercise the delta behavior).

THE CHECK, in one pass:

  1. Fetch the crates.io tarball for the pinned version (a local content cache is used
     only when its sha256 matches the recorded checksum). The tarball's sha256 is verified
     against the checksum recorded in `vendor/libp2p-stream/README.md` — this is the
     supply-chain identity pin: a substituted or tampered tarball fails here.
  2. Hash-compare every vendored file against its upstream counterpart. A file must be
     BYTE-IDENTICAL to upstream unless it is a documented delta (`DELTA_FILES` — the
     four README-documented production deltas plus the normalized manifest) or a
     local-only file with no upstream counterpart (`LOCAL_ONLY_FILES` — the README and
     the license text, which the tarball does not ship).
  3. Positive invariant: every delta file must still carry its REQUIRED MARKERS (e.g.
     `open_stream_on_connection`, the `(PeerId, ConnectionId, Stream)` item) — deleting a
     security-relevant delta bites even though delta files are otherwise allowed to
     differ. Every upstream `src/*.rs` production file must also still be vendored, so a
     silent deletion bites.

WHAT IT CANNOT CATCH, stated plainly: drift INSIDE the delta files that keeps the
required markers passes — the deltas are semantic (documented in prose in the vendored
README), not patches, so a marker-preserving edit to a delta file is indistinguishable
from the delta itself at this altitude; that residual risk is what the delta-focused unit
tests and code review cover. `Cargo.toml` is a wholesale-documented normalization and is
allowed to differ freely (its dependency pins are governed by `Cargo.lock`, not here).
The local-only files (README.md, LICENSE) have no upstream counterpart in the tarball, so
their content is asserted only to exist. And like every in-repo gate, editing this
script's constants together with the vendored tree defeats it — the pin protects against
upstream substitution and accidental drift, not against a malicious maintainer with write
access. The real check needs the network (or a checksum-matching cached tarball) and
FAILS CLOSED when neither is available: a drift check that silently passes when it cannot
check is worthless. `--self-test` needs no network — it exercises the comparison engine
over synthetic trees.

Sibling in shape to `check-mainline-client-only.py` (which guards the shipped Mainline
wiring); this one guards the vendored libp2p-stream tree itself.

Usage: check-vendored-libp2p-stream.py [--self-test]
Exit codes: 0 verified clean, 1 drift outside the documented deltas OR the tarball could
not be verified, 2 nothing was compared so nothing was proven.
"""

from __future__ import annotations

import hashlib
import io
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

# The provenance pin, byte-identical to the record in vendor/libp2p-stream/README.md.
# Any re-vendor of a new upstream version must update BOTH, deliberately.
CRATE_NAME = "libp2p-stream"
CRATE_VERSION = "0.4.0-alpha"
# The crates.io checksum of the pinned tarball (README.md: "crates.io checksum").
TARBALL_SHA256 = "1d6bd8025c80205ec2810cfb28b02f362ab48a01bee32c50ab5f12761e033464"
# The upstream git commit the tarball was published from (README.md provenance record;
# kept here so a drift report can name the exact source being compared against).
UPSTREAM_COMMIT = "7b9a558e3188eaf20a14bd8388d5e9b6e2aa9a23"
TARBALL_URL = f"https://crates.io/api/v1/crates/{CRATE_NAME}/{CRATE_VERSION}/download"
TARBALL_TOPDIR = f"{CRATE_NAME}-{CRATE_VERSION}"
VENDOR_DIR = "vendor/libp2p-stream"

# The vendored production files that are DOCUMENTED deltas from upstream and may differ.
# Each entry's required markers prove its delta is still carried: deleting the delta (a
# revert to upstream, or a marker-less rewrite) reddens the guard even though differing is
# otherwise allowed.
DELTA_FILES = {
    # The ConnectionId threading: the Handler stores and forwards its connection id.
    "src/behaviour.rs": ("connection_id",),
    # The deliberately narrow exact-connection API (no peer-wide fallback, no dial).
    "src/control.rs": ("open_stream_on_connection",),
    # The Handler's exact-connection field, forwarded with every inbound stream.
    "src/handler.rs": ("ConnectionId",),
    # The per-connection inbound item + sender bookkeeping + the try_recv replacement.
    "src/shared.rs": (
        "(PeerId, ConnectionId, Stream)",
        "sender_on_connection",
        "try_recv",
    ),
    # The normalized standalone manifest (rust-version dropped, dev-only deps and tests
    # omitted, dependency floor raised). Allowed to differ wholesale; no marker asserted.
    "Cargo.toml": (),
}

# Vendored files with NO upstream counterpart in the tarball (only their existence is
# asserted): the local provenance record and the license text, which crates.io tarballs
# of this crate do not ship.
LOCAL_ONLY_FILES = ("README.md", "LICENSE")


def sha256_of(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_tarball(data: bytes) -> str | None:
    """Return None when the tarball matches the recorded checksum, else a reason."""
    got = sha256_of(data)
    if got != TARBALL_SHA256:
        return (
            f"tarball sha256 {got} does not match the recorded pin {TARBALL_SHA256} "
            f"(README.md crates.io checksum) — the downloaded artifact is not the "
            f"pinned upstream source"
        )
    return None


def fetch_tarball() -> bytes:
    """Fetch the pinned tarball, preferring a local cache whose checksum matches.

    A cache hit is only used when it verifies against TARBALL_SHA256, so a stale or
    tampered cache entry is never trusted. Raises on network failure (the guard fails
    closed).
    """
    cache_dir = Path.home() / ".cache" / "nix-p2p" / "vendor-verify"
    cached = cache_dir / f"{CRATE_NAME}-{CRATE_VERSION}.crate"
    if cached.exists():
        data = cached.read_bytes()
        if verify_tarball(data) is None:
            return data
        print(
            "check-vendored-libp2p-stream: cached tarball fails the checksum pin; "
            "re-fetching",
            file=sys.stderr,
        )
    with urllib.request.urlopen(TARBALL_URL) as resp:
        data = resp.read()
    if verify_tarball(data) is not None:
        raise RuntimeError(
            "the downloaded tarball does not match the recorded checksum; refusing to "
            "compare against an unverified source"
        )
    cache_dir.mkdir(parents=True, exist_ok=True)
    cached.write_bytes(data)
    return data


def verify_tree(vendor_root: Path, upstream_root: Path) -> tuple[list[str], int]:
    """Compare a vendored tree against an extracted upstream tarball root.

    Returns (violations, files_compared). The rules, one place:
      * every upstream src/*.rs must still be vendored (silent deletion bites);
      * every vendored file must be byte-identical to upstream UNLESS it is a documented
        delta (which must still carry its required markers) or a local-only file;
      * anything else — an unexpected new file, a byte edit to a non-delta file — is drift.
    """
    violations: list[str] = []
    compared = 0
    upstream_src = upstream_root / "src"
    vendor_src = vendor_root / "src"

    for up in sorted(upstream_src.rglob("*.rs")):
        rel = up.relative_to(upstream_src)
        if not (vendor_src / rel).is_file():
            violations.append(
                f"src/{rel.as_posix()}: upstream production file is MISSING from the "
                f"vendored tree (upstream {CRATE_VERSION} @ {UPSTREAM_COMMIT})"
            )

    for vf in sorted(vendor_root.rglob("*")):
        if not vf.is_file():
            continue
        rel = vf.relative_to(vendor_root).as_posix()
        if rel in LOCAL_ONLY_FILES:
            compared += 1
            continue
        compared += 1
        if rel in DELTA_FILES:
            try:
                text = vf.read_text()
            except (UnicodeDecodeError, OSError) as exc:
                violations.append(f"{rel}: cannot be read ({exc})")
                continue
            for marker in DELTA_FILES[rel]:
                if marker not in text:
                    violations.append(
                        f"{rel}: documented-delta marker {marker!r} is GONE — the "
                        f"vendored delta this guard exists to carry was deleted or "
                        f"rewritten without it"
                    )
            continue
        up = upstream_root / rel
        if not up.is_file():
            violations.append(
                f"{rel}: NOT in the pinned upstream tarball and NOT a documented delta "
                f"or local-only file — an unexpected file in the vendored tree"
            )
        elif up.read_bytes() != vf.read_bytes():
            violations.append(
                f"{rel}: differs from the pinned upstream tarball outside the documented "
                f"deltas (vendor/libp2p-stream/README.md)"
            )
    return (violations, compared)


def run(vendor_root: Path, upstream_root: Path) -> int:
    violations, compared = verify_tree(vendor_root, upstream_root)
    if compared == 0:
        print(
            "check-vendored-libp2p-stream: FAIL — nothing was compared, nothing proven",
            file=sys.stderr,
        )
        return 2
    if violations:
        print("check-vendored-libp2p-stream: FAIL", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1
    print(
        f"check-vendored-libp2p-stream: OK ({compared} vendored file(s) match the pinned "
        f"upstream {CRATE_NAME} {CRATE_VERSION} @ {UPSTREAM_COMMIT}, checksum-verified, "
        f"outside the documented deltas)"
    )
    return 0


# --- self-test: synthetic trees, no network, planted drift on COPIES ---------------
#
# The synthetic pair mirrors the real shapes: an upstream crate root (src/ + manifest +
# upstream-only extras) and a vendored tree (identical non-delta files, marker-carrying
# delta files, a wholesale-different manifest, local-only README/LICENSE).
UPSTREAM_SRC_FILES = {
    "lib.rs": "pub mod behaviour;\n",
    "upgrade.rs": "pub fn upgrade() {}\n",
    "behaviour.rs": "pub struct Behaviour;\n",
    "control.rs": "pub struct Control;\n",
    "handler.rs": "pub struct Handler;\n",
    "shared.rs": "pub struct Shared;\n",
}
DELTA_FILE_BODIES = {
    "behaviour.rs": "pub struct Behaviour { connection_id: u64 }\n",
    "control.rs": (
        "impl Control {\n"
        "    pub async fn open_stream_on_connection(&mut self) -> io::Result<Stream> {}\n"
        "}\n"
    ),
    "handler.rs": "pub struct Handler { connection: ConnectionId }\n",
    "shared.rs": (
        "pub type Item = (PeerId, ConnectionId, Stream);\n"
        "pub fn sender_on_connection() {}\n"
        "while let Ok(x) = receiver.try_recv() {}\n"
    ),
}


def make_upstream(td: Path) -> Path:
    root = td / "upstream" / TARBALL_TOPDIR
    src = root / "src"
    src.mkdir(parents=True)
    for name, body in UPSTREAM_SRC_FILES.items():
        (src / name).write_text(body)
    (root / "Cargo.toml").write_text(
        '[package]\nname = "upstream"\nrust-version = "1.83.0"\n'
    )
    # Upstream-only files the vendor deliberately omits.
    (root / "tests").mkdir()
    (root / "tests" / "lib.rs").write_text("mod upstream_only_test;\n")
    (root / "CHANGELOG.md").write_text("changelog\n")
    return root


def make_vendor(td: Path) -> Path:
    root = td / "vendor"
    src = root / "src"
    src.mkdir(parents=True)
    # Non-delta files: byte-identical to upstream.
    for name in ("lib.rs", "upgrade.rs"):
        (src / name).write_text(UPSTREAM_SRC_FILES[name])
    # Delta files: differ from upstream and carry their required markers.
    for name, body in DELTA_FILE_BODIES.items():
        (src / name).write_text(body)
    (root / "Cargo.toml").write_text('[package]\nname = "vendored"\n')
    (root / "README.md").write_text("provenance record\n")
    (root / "LICENSE").write_text("MIT license text\n")
    return root


def self_test() -> int:
    """Prove the comparison engine bites: clean pair passes; each planted drift on a
    COPY of the vendor tree fails. The stated limit is asserted too — a marker-preserving
    edit inside a delta file passes, because the deltas are semantic, not patches."""
    ok = True
    with tempfile.TemporaryDirectory() as td_raw:
        td = Path(td_raw)
        upstream = make_upstream(td)

        def verdict(vendor: Path) -> tuple[int, list[str]]:
            violations, _ = verify_tree(vendor, upstream)
            return (1 if violations else 0), violations

        # (label, mutation over a fresh copy, want_exit)
        cases: list[tuple[str, object, int]] = [
            ("clean vendored tree", None, 0),
            (
                "planted drift: byte edit to a NON-delta file",
                lambda v: (v / "src" / "lib.rs").write_text(
                    "pub mod behaviour;\n// hostile or accidental edit\n"
                ),
                1,
            ),
            (
                "planted drift: a marker-less edit inside a delta file",
                lambda v: (v / "src" / "control.rs").write_text(
                    "pub struct Control;\n"  # the delta marker is gone with the delta
                ),
                1,
            ),
            (
                "planted drift: an unexpected new file",
                lambda v: (v / "src" / "evil.rs").write_text("pub fn evil() {}\n"),
                1,
            ),
            (
                "planted drift: an upstream src file deleted",
                lambda v: (v / "src" / "upgrade.rs").unlink(),
                1,
            ),
            (
                "stated limit: a marker-PRESERVING edit inside a delta file passes",
                lambda v: (v / "src" / "shared.rs").write_text(
                    DELTA_FILE_BODIES["shared.rs"] + "// still carries every marker\n"
                ),
                0,
            ),
        ]
        for i, (label, mutate, want) in enumerate(cases):
            vendor = make_vendor(td / f"case_{i}")
            if mutate is not None:
                mutate(vendor)
            got, violations = verdict(vendor)
            status = "PASS" if got == want else "FAIL"
            if got != want:
                ok = False
                print(
                    f"  self-test [FAIL] {label}: got exit {got}, want {want} "
                    f"({violations})",
                    file=sys.stderr,
                )
            else:
                print(f"  self-test [{status}] {label}: got exit {got}, want {want}")

    # The checksum pin bites both ways: arbitrary data is rejected against the recorded
    # pin, and the accept path works when the pin matches the data's own digest (the pin
    # is temporarily rewritten to the sample's digest, never the reverse).
    sample = b"sample tarball bytes"
    if verify_tarball(sample) is None:
        print(
            "  self-test [FAIL] checksum pin: accepts a wrong tarball", file=sys.stderr
        )
        ok = False
    else:
        print("  self-test [PASS] checksum pin: wrong tarball rejected")
    saved_pin = TARBALL_SHA256
    try:
        globals()["TARBALL_SHA256"] = sha256_of(sample)
        if verify_tarball(sample) is None:
            print("  self-test [PASS] checksum pin: a matching digest is accepted")
        else:
            print(
                "  self-test [FAIL] checksum pin: rejects its own pinned digest",
                file=sys.stderr,
            )
            ok = False
    finally:
        globals()["TARBALL_SHA256"] = saved_pin

    if ok:
        print(
            "check-vendored-libp2p-stream --self-test: OK (the guard bites on every "
            "planted drift, and its stated limit is demonstrated, not hidden)"
        )
        return 0
    print("check-vendored-libp2p-stream --self-test: FAILED", file=sys.stderr)
    return 1


def main(argv: list[str]) -> int:
    if "--self-test" in argv[1:]:
        # Exclusive: mirrors the sibling source guards' self-test discipline.
        return self_test()
    repo = Path(__file__).resolve().parent.parent
    vendor_root = repo / VENDOR_DIR
    if not vendor_root.is_dir():
        print(
            f"check-vendored-libp2p-stream: FAIL — {VENDOR_DIR} does not exist; "
            f"nothing to verify",
            file=sys.stderr,
        )
        return 1
    try:
        data = fetch_tarball()
    except (OSError, RuntimeError) as exc:
        print(
            f"check-vendored-libp2p-stream: FAIL — the pinned upstream tarball could not "
            f"be fetched or verified ({exc}); failing CLOSED rather than passing "
            f"unverified",
            file=sys.stderr,
        )
        return 1
    with tempfile.TemporaryDirectory() as td_raw:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
            tar.extractall(td_raw, filter="data")
        upstream_root = Path(td_raw) / TARBALL_TOPDIR
        if not upstream_root.is_dir():
            print(
                "check-vendored-libp2p-stream: FAIL — the verified tarball does not "
                f"contain the expected top directory {TARBALL_TOPDIR!r}",
                file=sys.stderr,
            )
            return 1
        return run(vendor_root, upstream_root)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
