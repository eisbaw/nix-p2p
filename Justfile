# Canonical gates for nix-p2p (TESTING.md "Negative feedback").
# Run these inside `nix develop`; `_toolchain` below enforces it.
# `nix flake check` runs build/clippy/fmt/test/independence again inside the
# sandbox - use it for CI and to catch anything that only passes against a
# warm ./target.

# Show the available gates.
default:
    @just --list

# Refuse to run gates against anything but the pinned toolchain derivation.
_toolchain:
    #!/usr/bin/env bash
    set -euo pipefail
    : "${NIX_P2P_TOOLCHAIN:?not set - run gates inside: nix develop -c just ...}"
    # Checking every tool, not just cargo: a stray rustfmt or clippy from
    # another derivation is exactly the phantom-failure source the pinning
    # exists to prevent.
    for tool in cargo rustc cargo-clippy rustfmt; do
        resolved=$(command -v "${tool}" || true)
        case "${resolved}" in
            "${NIX_P2P_TOOLCHAIN}"/*) ;;
            *)
                echo "${tool} resolves to '${resolved:-<not found>}', not the pinned toolchain ${NIX_P2P_TOOLCHAIN}" >&2
                exit 1
                ;;
        esac
    done
    # The env var above says where the toolchain is; rust-toolchain.toml says
    # which one it must be. Checking against the file keeps the single source
    # of truth authoritative - otherwise exporting NIX_P2P_TOOLCHAIN=/nix/store
    # reinstates the weak "any cargo in the store" check this replaced.
    channel=$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)
    case "${channel}" in
        [0-9]*)
            reported=$(rustc --version)
            case "${reported}" in
                "rustc ${channel} "*) ;;
                *)
                    echo "rustc reports '${reported}' but rust-toolchain.toml pins ${channel}" >&2
                    exit 1
                    ;;
            esac
            ;;
    esac

# Refuse to start a disk-heavy recipe below NIX_P2P_MIN_FREE_GIB free (default 15
# GiB), pointing at `just reclaim`, INSTEAD of a mid-run 100%-full crash that also
# kills the shell's output capture and manufactures false gate results (TASK-54).
# The heavy recipes list this FIRST so it fires before nix/python/cargo spin up.
# Override the threshold with NIX_P2P_MIN_FREE_GIB=<gib> for tests/demos. Integer
# math only (owner no-float rule).
_headroom:
    #!/usr/bin/env bash
    set -euo pipefail
    min_gib="${NIX_P2P_MIN_FREE_GIB:-15}"
    avail=$(df -B1 --output=avail . | tail -n1 | tr -d ' ')
    avail="${avail:-0}"
    min_bytes=$(( min_gib * 1024 * 1024 * 1024 ))
    if (( avail < min_bytes )); then
        echo "DISK HEADROOM TOO LOW: $(( avail / 1024 / 1024 / 1024 )) GiB free, need ${min_gib} GiB." >&2
        echo "Run 'just reclaim' to free rebuildable artifacts + podman, then retry." >&2
        echo "(Override with NIX_P2P_MIN_FREE_GIB=<gib> only if you know the run fits.)" >&2
        exit 1
    fi

# Only THIS user's podman objects and THIS project's rebuildable artifacts. Retains
# current+previous fixture generations, prunes stale worktrees, and clears cargo
# targets: cargo-sweep prunes STALE artifacts but KEEPS the current dep cache, so the
# next build is incremental (NOT cold). Set NIX_P2P_RECLAIM_MAXSIZE for an aggressive cap.
# See scripts/reclaim.sh.
# Reclaim this project's rebuildable footprint and rootless Podman objects safely.
reclaim: _python
    scripts/reclaim.sh

# Refuse to run the fixture gates against anything but the pinned Python.
# Without this, `${NIX_P2P_PYTHON}/bin/python3` expands to `/bin/python3`
# outside `nix develop` - which EXISTS on Debian and Ubuntu, so the run would
# reach a system Python and die with an opaque missing-cryptography traceback
# instead of saying what is actually wrong.
_python:
    #!/usr/bin/env bash
    set -euo pipefail
    : "${NIX_P2P_PYTHON:?not set - run gates inside: nix develop -c just ...}"
    : "${NIX_P2P_NIX:?not set - run gates inside: nix develop -c just ...}"
    for tool in "${NIX_P2P_PYTHON}/bin/python3" "${NIX_P2P_NIX}/bin/nix"; do
        test -x "${tool}" || { echo "${tool} is not executable" >&2; exit 1; }
    done

# ---- Gates: one recipe per check ----
# Each recipe below runs exactly one check, and CI runs each as its own job:
# .gitlab-ci.yml is the list of what gates a change. Locally, compose them at
# the call site, e.g. `just build clippy fmt-check cargo-test`. `script` takes
# the rest of the line as its arguments, so give it its own `just` call.

# Compile the whole workspace, tests and benches included.
build: _toolchain
    cargo build --locked --workspace --all-targets

# Clippy over every workspace target; warnings are errors.
clippy: _toolchain
    cargo clippy --locked --workspace --all-targets -- -D warnings

# rustfmt drift over the workspace (`just fmt` fixes it).
fmt-check: _toolchain
    cargo fmt --all --check

# Compile-check every coverage-guided fuzz target against fuzz/Cargo.lock on the
# pinned stable toolchain (FAST lint gate so crate changes cannot silently break
# fuzz targets).
fuzz-check: _toolchain
    cd fuzz && cargo check --locked --bins

# Run all Kani proofs, or select a package and optionally one harness.
kani package="" harness="":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${NIX_P2P_KANI:-}" ]; then
        exec nix develop .#kani -c just kani {{quote(package)}} {{quote(harness)}}
    fi
    packages=(peer-fabric fabric-libp2p daemon-core daemon-libp2p)
    if [[ -n {{quote(package)}} ]]; then packages=({{quote(package)}}); fi
    args=()
    if [[ -n {{quote(harness)}} ]]; then args=(--harness {{quote(harness)}}); fi
    for pkg in "${packages[@]}"; do
        cargo-kani kani --lib -p "$pkg" "${args[@]}"
    done

# Run inside nix develop .#kani so all packages use the same verifier.
kani-full:
    python3 scripts/kani_full.py --self-test
    python3 scripts/kani_full.py

# Ruff lint over scripts/: the gate scripts are safety-critical and the repo gates at -D warnings.
ruff-check: _python
    ruff check scripts

# Ruff format drift over scripts/.
ruff-format-check: _python
    ruff format --check scripts

# Guard: no Rust proptest hardcodes `cases` ignoring PROPTEST_CASES.
check-proptest: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-proptest-cases.py --self-test
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-proptest-cases.py

# The vendored `mainline` client-only patch, semantically: a no_adaptive node
# stays a client when not firewalled, and its positive control (a stock node
# under the same condition) does promote. The `adaptive` filter selects exactly
# those two tests; reverting the `if self.no_adaptive { return; }` guard fails it.
# Vendored mainline client-only oracle (negative test + positive control).
mainline-client-only-oracle: _toolchain
    cargo test --locked --manifest-path vendor/mainline/Cargo.toml adaptive

# One gate script from scripts/ with the pinned Python: a source-policy guard
# (check-no-floats, check-independence, ...), a guard's `--self-test` that
# proves it bites, a container-free self-test of an evidence instrument
# (measure, scalefit, ...), or a check over the fast fixture tier
# (check-fixtures, check-golden-vectors, ...), which fails closed until
# `just fixtures` has generated that tier.
# Run one gate script, e.g. `just script check-no-floats` or `just script measure --self-test`.
script name *args: _toolchain _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/{{ name }}.py {{ args }}

# Standalone (no _toolchain prereq) because cargo-deny reads Cargo.lock directly
# and does not use the pinned rustc, and because TASK-230's CI must call this
# recipe verbatim. NOTE: `check advisories` fetches the RustSec advisory-db from
# GitHub, so this recipe needs network (fine locally and on Determinate-Nix CI).
# A non-zero exit means a real advisory/license/source violation - see the
# printed RUSTSEC IDs; do not suppress without a filed follow-up task.
# Supply-chain gate: RustSec advisories + licenses + bans + sources (deny.toml).
audit:
    cargo deny check

# Check locked dependencies against a fresh, isolated RustSec snapshot.
release-audit: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/release_audit.py

# CI-side mirror of the local .git/hooks/commit-msg guard (TASK-230): so a hook
# bypassed with `git commit --no-verify` is still caught on the remote. The regex
# is kept byte-identical to the hook. RANGE defaults to the tip commit; CI passes
# the push/PR range (e.g. origin/master..HEAD). Defensive by construction: if the
# base of RANGE is not a resolvable commit (shallow clone / brand-new branch /
# first CI run) it falls back to scanning HEAD alone, so it never manufactures a
# failure from a missing ref - it only fails on an actual forbidden trailer.
# Reject AI/co-author credit in every commit message in RANGE (mirrors the hook).
check-commit-msg range="HEAD~1..HEAD":
    #!/usr/bin/env bash
    set -euo pipefail
    range="{{ range }}"
    base="${range%%..*}"
    if [ -z "${range}" ] || [ "${base}" = "${range}" ] \
       || ! git rev-parse --verify --quiet "${base}^{commit}" >/dev/null 2>&1; then
        echo "check-commit-msg: base of '${range}' unresolvable; scanning HEAD only" >&2
        range=""
    fi
    if [ -n "${range}" ]; then
        shas="$(git rev-list "${range}" 2>/dev/null || true)"
    else
        shas=""
    fi
    [ -n "${shas}" ] || shas="$(git rev-parse HEAD)"
    bad=0
    while IFS= read -r sha; do
        [ -n "${sha}" ] || continue
        if git log -1 --format=%B "${sha}" \
           | grep -qiE 'co-authored-by:.*(claude|anthropic|noreply@anthropic)|generated with.*(claude|claude code)|🤖 generated'; then
            echo "commit-msg policy VIOLATION in ${sha}: AI/co-author credit is not allowed (disclose in README.md)." >&2
            bad=1
        fi
    done <<< "${shas}"
    exit "${bad}"

# Rust unit and integration tests, in-process (no containers). The Rust `prop_*`
# properties run here at a FIXED seed (prop_support::runner); `just prop` runs
# the same properties at a free seed for exploration.
# Run the workspace's unit and integration tests.
cargo-test: _headroom _toolchain
    cargo test --locked --workspace --no-fail-fast

# Exercise real loopback listeners and lower only the disposable child's limits.
security-listeners: _headroom _toolchain _python
    cargo build --locked --bin daemon-libp2p --bin testproxy
    "${NIX_P2P_PYTHON}/bin/python3" scripts/test_security_listeners.py -v

# Require all network sentinels in a namespace with no external interfaces.
referral-canaries: _toolchain _headroom
    bash scripts/referral-canaries.sh

resource-lifecycle profile="mr": _toolchain
    bash scripts/resource-lifecycle.sh {{quote(profile)}}

threat-model: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/threat_model.py

# Real nix accepts the daemon's rewritten narinfo + raw nar (none/xz/zstd) and
# rejects a signed-field mutation. Depends on `build` for the daemon-libp2p
# binary the check drives, built exactly as the workspace build builds it.
# Prove real nix accepts the daemon's narinfo rewrite and rejects a mutated one.
rewrite-realnix: build _python fixtures
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-rewrite-realnix.py

# Rust property tests at a FREE/random seed and many cases (EXPLORATION mode).
# Run deliberately, not on every cycle: `cargo-test` runs the SAME properties at
# a FIXED seed so the gate stays deterministic. Seeded via daemon-core's
# prop_support::runner (PROPTEST_FREE_SEED); override the count with
# PROPTEST_CASES. The Python counterpart is `just script prop_tests --explore`.
# Explore the Rust property tests at a free seed.
# `just prop` explores every crate's properties; `just prop <crate>` one (CI runs one
# job per crate, the PROP_CRATE matrix; scripts/check-ci-fuzz.py keeps the list and CI
# in step).
prop *crates: _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    crates="{{ crates }}"
    for crate in ${crates:-$(just prop-crates)}; do
        PROPTEST_FREE_SEED=1 PROPTEST_CASES="${PROPTEST_CASES:-1024}" \
            cargo test --locked --lib -p "${crate}" prop_
    done

# The crates with Rust `prop_*` property tests, one per line.
prop-crates:
    @printf '%s\n' daemon-core peer-fabric fabric-libp2p

# BROAD/SLOW fuzz tier (TASK-282 AC#4, TASK-296): structured proptest fuzzers over
# the untrusted wire/parse surfaces - the multiaddr LAN-provenance classifier, the
# /nar/4 bao leaf+proof decoder, the signed provider-record decode+verify, the
# narinfo parser, and the async /nar/4 fetch + serve FRAMING loops over a scripted
# socket. Targets are `#[ignore]`d so `cargo-test` never runs them; each runs
# BOUNDED at a FREE seed under a wall-clock cap, and ANY failure fails the recipe.
# Stable toolchain; the coverage-guided nightly tier is `just fuzz`. CI runs each
# target as its own job (`fuzz-proptest`), not this recipe. On a failure follow
# fuzz/README.md's triage runbook. Non-masking: runs every target, exits 1 if any.
# Run every structured fuzz target bounded (BROAD tier, never the fast loop).
fuzz-smoke: _toolchain
    #!/usr/bin/env bash
    set -uo pipefail
    rc=0
    for target in $(bash scripts/fuzz_proptest.sh --list); do
        bash scripts/fuzz_proptest.sh "${target}" || rc=1
    done
    if [ "${rc}" -eq 0 ]; then echo "fuzz-smoke: all targets OK (bounded run)"; else echo "fuzz-smoke: FAILURES above" >&2; fi
    exit "${rc}"

# One structured fuzz target (the registry and its knobs: scripts/fuzz_proptest.sh).
# CI runs one job per target (FUZZ_PROPTEST matrix).
# Run one bounded proptest fuzz target at a free seed.
fuzz-proptest target: _toolchain
    bash scripts/fuzz_proptest.sh {{ target }}

# COVERAGE-GUIDED fuzz tier (TASK-296 AC#1, TASK-113): cargo-fuzz / libFuzzer +
# AddressSanitizer over the PUBLIC untrusted decoders (fuzz/fuzz_targets/). Needs
# NIGHTLY, so it runs inside `nix develop .#fuzz` (its own locked nightly, its own
# target dir) and is never part of `cargo-test` or `nix flake check`. CI runs each
# target as its own job (`fuzz-libfuzzer`).
# Each target is time-boxed (FUZZ_SECONDS, default 60); new coverage-increasing
# inputs go to the git-ignored fuzz/corpus-gen/<target>/, the committed
# fuzz/corpus/<target>/ seeds are read-only inputs. A crash leaves its input in
# fuzz/artifacts/<target>/ and fails the recipe; triage per fuzz/README.md.
# Usage: `just fuzz` (all targets) or `just fuzz claim_decode` (one).
# Run the coverage-guided cargo-fuzz targets time-boxed (nightly, BROAD tier).
fuzz *targets:
    nix develop .#fuzz -c bash scripts/fuzz.sh {{targets}}

# Regenerate the signed fixture cache - fast tier (none/xz/zstd, <1 MiB).
fixtures: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/gen-fixtures.py

# The slow-tier counterpart of `just fixtures`: deliberately not a gate
# dependency and not a flake check, because the payload must stay out of the
# fast loop and out of the devshell closure - but the 110 MiB path still has
# to be verified by something, so this recipe gates it rather than only
# building it.
# Regenerate and verify the fixture cache including the 110 MiB payload.
fixtures-large: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/gen-fixtures.py --large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-fixtures.py --require-tier full

# Build and gate the opt-in 128-member wide fixture under fixtures/out-wide.
fixtures-wide: _headroom _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/gen-fixtures.py --wide
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-fixtures.py --require-tier wide

# Rebuilds every payload derivation and compares against the realised output.
# Slow by construction, so it is not a CI gate - but it is REQUIRED before
# the J2 baseline is recorded: `just script check-fixtures` only proves export is repeatable,
# which a nondeterministic payload would pass forever once realised.
# Prove the fixture payloads BUILD deterministically, not just export so.
fixtures-verify-rebuild: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-rebuild.py

# Prove each wide member and its root rebuild identically on this host.
fixtures-wide-verify-rebuild: _headroom _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/check-rebuild.py --wide

# A Nix binary cache is static files, so any file server does; the containers
# in task-5 serve the same tree their own way. Served through `current`, the
# published-generation symlink every consumer resolves - never a generation
# directly, which would go stale the moment the fixture is regenerated.
# Serve the fixture cache as a mock upstream on 127.0.0.1.
fixtures-serve port="8080": _python
    "${NIX_P2P_PYTHON}/bin/python3" -m http.server --bind 127.0.0.1 --directory fixtures/out/current/cache {{ port }}

# Apply rustfmt in place; `just fmt-check` is what enforces it.
fmt: _toolchain
    cargo fmt --all

# Build the flake packages that container images and the NixOS module consume.
package:
    nix build --no-link --print-out-paths .#daemon .#testproxy

# The e2e gate (task-5): rootless-podman-pod scenario runner driving
# client(real nix) -> daemon -> testproxy -> mock-origin, asserting the
# TESTING.md oracles. Depends on the full-tier fixtures (the 110 MiB payload is
# part of S1's byte/egress oracles) and on the fail-closed check-fixtures gate,
# which the harness itself invokes before serving anything. SLOW tier: a
# scenario takes from ~11 s (the pod-setup floor) to a few minutes.
# One scenario per invocation; CI runs each scenario as its own job and
# scripts/check-ci-scenarios.py keeps that list complete. Concurrent runs need
# distinct NIX_P2P_E2E_RUN_ID and NIX_P2P_E2E_HOST_PORT_BASE (CI sets both).
# Run all registered scenarios with the same checks and image as CI.
e2e: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/e2e_harness.py

# Run one e2e scenario, e.g. `just e2e-scenario s1-byte-and-counts`.
e2e-scenario name: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/e2e_harness.py --only {{ quote(name) }}

# Every scenario in turn, locally: `just e2e-list | xargs -n1 just e2e-scenario`.
# List the e2e scenario names.
e2e-list: _python
    @"${NIX_P2P_PYTHON}/bin/python3" scripts/e2e_harness.py --list

# Scoped to the harness's own label - never the fixture tree. Also the manual
# counterpart of the Ctrl-C leak trap. With NIX_P2P_E2E_RUN_ID set (CI does) it
# removes only that run's objects, so concurrent runs survive. Without it, it sweeps
# every e2e run's pods/containers/networks and also prunes dangling podman images
# and unused volumes - the leftovers a bare `pod rm` leaves behind.
# For a deeper reclaim (cargo target, fixtures, build cache) use `just reclaim`.
# Tear down every pod/container/network the e2e harness created + prune dangling images/volumes.
e2e-clean:
    "${NIX_P2P_PYTHON}/bin/python3" scripts/e2e_harness.py --clean

# The NixOS VM truth layer (task-10): real nix-daemon + systemd + the NixOS
# module. Builds ONE dedicated flake package (packages.x86_64-linux.vm-test),
# NOT a flake check - a VM test under `checks` would make `nix flake check` and
# the devshell boot QEMU (task-1 codex finding 4), so it is invoked directly
# here and only here. Proves S1 byte-identity through the daemon, S2 fallback
# with the daemon stopped, and the module's daemon-off additive invariant.
# SLOW tier: boots three QEMU VMs, needs /dev/kvm; minutes, not seconds.
# Run the NixOS VM test (real nix-daemon + systemd).
e2e-vm target="vm-test":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]; then
        test -c /dev/kvm || { echo 'This CI runner has no /dev/kvm.' >&2; exit 1; }
        # Ephemeral hosted runner: the sandbox's nixbld users need KVM too.
        sudo chmod a+rw /dev/kvm
    fi
    nix build -L --no-link '.#{{target}}'

# The NAT-traversal VM truth layer (TASK-207): two NixOS VMs EACH behind its OWN
# NAT + a public circuit-v2 relay, driving the shipped services.nix-p2p module +
# daemon-libp2p. GATED proofs: the real-NAT boundary, relay reservation, kad record
# discovery, byte-identical NAR carriage through the relay, and the warm single-
# variable relay-UP succeeds / relay-DOWN circuit-unreachable load-bearing bite.
# After that bite, the same consumer also proves production upstream fallback for
# an already-raw Compression:none fixed-point URL by retrying against a runtime-
# activated NAR at the unchanged HTTP URL. Compressed-to-raw fallback remains a
# separate product gap. A PACKAGE; needs /dev/kvm.
# HEAVY (boots 6 QEMU VMs: gwa, gwb, nodea, nodeb, relay, zboot).
# Run the NAT-traversal NixOS VM test (relay circuit-v2 over real NAT).
e2e-nat-vm: _headroom (e2e-vm "nat-vm-test")

# TASK-282 AC#3 / TASK-298 -- the value-thesis measurement, a BROAD opt-in tier, NEVER the
# fast loop. It measures the REAL peer-vs-CDN TRANSPORT: the peer's ACTUAL /nar/4 zstd wire
# bytes vs the CDN's real compressed download, on IDENTICAL real cache.nixos.org store paths
# (joined by store_hash). Run the PEER arm FIRST (it defines the cohort), then the CDN arm
# over that same cohort, then finalize:
#   value-thesis-vm  : the PEER arm -- a three-node LAN KVM VM (needs /dev/kvm) that serves a
#                      cohort of real cache paths over /nar/4 and captures the provider's OWN
#                      logged response_protocol_bytes (the real zstd wire transport) + kad
#                      discovery latency + warm transfer time. Emits one peer-<hash>.json per
#                      path. This is the value-thesis quantity, NOT the uncompressed NarSize.
#   value-thesis-cdn : the CDN arm on REAL cache.nixos.org over verified TLS (needs host
#                      internet egress). Use --cohort-from-peer to measure EXACTLY the peer
#                      cohort so the finalizer can JOIN the arms. Writes a MANIFEST the
#                      finalizer enforces fail-closed.
#   value-thesis     : re-derive from RAW captures (fail-closed: manifest cohort, malformed-
#                      raises, derived provenance, present-but-invalid-peer-fails, aggregate-
#                      in-[min,max], CONTENT-match per store_hash) -> verdict.json. The
#                      headline is the peer-zstd:CDN-zstd transport band (exact rationals,
#                      magnitude-only); wall clocks stay separate magnitudes, never a sign,
#                      and the CDN wall clock is a single-stream lower bound (no speed-win).
# Measure the CDN arm against REAL cache.nixos.org over verified TLS (BROAD).
# For the value thesis: `just value-thesis-cdn --cohort-from-peer` (run value-thesis-vm first).
value-thesis-cdn *ARGS: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/value_thesis.py cdn {{ ARGS }}

# Build+run the PEER arm KVM VM; refresh the per-path captures in evidence (BROAD, /dev/kvm).
value-thesis-vm: _headroom _python
    #!/usr/bin/env bash
    set -euo pipefail
    out=$(nix build -L --no-link --print-out-paths .#value-thesis-vm-test)
    rm -rf evidence/task-282/peer
    mkdir -p evidence/task-282/peer
    cp "$out"/peer-*.json evidence/task-282/peer/
    echo "wrote $(ls evidence/task-282/peer/peer-*.json | wc -l) peer capture(s) to evidence/task-282/peer/"

# Lock the tournament closure's narinfos from cache.nixos.org (needs network; default attr mpv).
vm-tournament-lock *ARGS: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/vm_tournament_cdn.py lock {{ ARGS }}

# Measure this host's cache.nixos.org RTT + bandwidth into nixos/vm-tournament/cdn-link.json.
vm-tournament-measure: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/vm_tournament_cdn.py measure

# Compare verified /nar/4 body codecs on every NAR in the locked mpv closure.
lan-codec-sweep: _headroom _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export LAN_FLAKE="git+file://$PWD?rev=$(git rev-parse HEAD)"
    corpus=$(nix build --no-link --print-out-paths --impure --expr '
        let f = builtins.getFlake (builtins.getEnv "LAN_FLAKE");
        in import ./nixos/lan-codec-corpus.nix {
          pkgs = import f.inputs.nixpkgs { system = builtins.currentSystem; };
        }')
    mkdir -p artifacts
    rows=$(mktemp "$PWD/artifacts/lan-codecs.XXXXXXXX")
    LAN_CORPUS="$corpus" LAN_ROWS="$rows" \
        cargo test --release --locked -p fabric-libp2p --lib nar_v4::sweep::measure_lan_codecs -- --exact --ignored --nocapture
    test -s "$rows"
    if [[ -v LAN_CHUNKS ]]; then
        mv "$rows" artifacts/lan-chunks.csv
    else
        mv "$rows" artifacts/lan-codecs.csv
    fi

# Sequential keyless VM comparison on the same runner. Defaults to v0.2.0.
vm-lan-codecs: _headroom _python
    #!/usr/bin/env bash
    set -euo pipefail
    export LAN_RUN="$(date -u +%s%N)-$$"
    "${NIX_P2P_PYTHON}/bin/python3" scripts/test_lan_codec_vm.py
    export LAN_RELEASE="git+file://$PWD?rev=fe0e0040a7815c14bc2d5444715f97af5acfe089"
    root="artifacts/lan-codecs/$LAN_RUN"
    variants=(zstd-1 raw lz4-32 lz4-1 release)
    if [[ "${LAN_VM_CHUNKS:-}" == 1 ]]; then
        variants=(release lz4-128k zstd-1-128k zstd-1)
    elif [[ -n "${LAN_ZSTD_BASE:-}" ]]; then
        [[ "$LAN_ZSTD_BASE" =~ ^[0-9a-f]{40}$ ]]
        export LAN_RELEASE="git+file://$PWD?rev=$LAN_ZSTD_BASE"
        variants=(zstd-1 zstd-1-head)
    fi
    for variant in "${variants[@]}"; do
        if [[ "$variant" == zstd-1-head ]]; then
            export LAN_RELEASE="git+file://$PWD?rev=$(git rev-parse HEAD)"
        fi
        export LAN_VARIANT="${variant%-head}" LAN_SAMPLE="$LAN_RUN-$variant"
        out=$(nix build --no-link --print-out-paths --impure --expr '
            import ./nixos/vm-lan-codec.nix {
              release = builtins.getFlake (builtins.getEnv "LAN_RELEASE");
              variant = builtins.getEnv "LAN_VARIANT";
              run = builtins.getEnv "LAN_SAMPLE";
            }')
        dest="$root/$variant"
        mkdir -p "$dest"
        cp "$out/results.json" "$out/results.txt" "$dest/"
        "${NIX_P2P_PYTHON}/bin/python3" scripts/lan_codec_vm.py "$dest/results.json" | tee "$dest/summary.csv"
    done

# Fresh signed and keyless full-store measurements, including a provider restart.
vm-lan-parity: _headroom
    #!/usr/bin/env bash
    set -euo pipefail
    export LAN_RUN="$(date -u +%s%N)-$$"
    export LAN_FLAKE="git+file://$PWD?rev=$(git rev-parse HEAD)"
    profiles=(keyless signed)
    if [[ "${LAN_RESTART_CHECK:-}" == 1 ]]; then
        profiles=(release keyless)
    elif [[ -n "${LAN_TRANSFER_BASE:-}" ]]; then
        [[ "$LAN_TRANSFER_BASE" =~ ^[0-9a-f]{40}$ ]]
        profiles=(baseline keyless)
    fi
    for profile in "${profiles[@]}"; do
        export LAN_PROFILE="$profile"
        export LAN_BINARY="$LAN_FLAKE"
        if [[ "$profile" == release ]]; then
            export LAN_PROFILE=keyless
            export LAN_BINARY="git+file://$PWD?rev=fe0e0040a7815c14bc2d5444715f97af5acfe089"
        elif [[ "$profile" == baseline ]]; then
            export LAN_PROFILE=keyless
            export LAN_BINARY="git+file://$PWD?rev=$LAN_TRANSFER_BASE"
        fi
        out=$(nix build --no-link --print-out-paths --impure --expr '
            let
              f = builtins.getFlake (builtins.getEnv "LAN_FLAKE");
              system = "x86_64-linux";
              compare = builtins.getEnv "LAN_RESTART_CHECK" == "1" || builtins.getEnv "LAN_TRANSFER_BASE" != "";
            in import ./nixos/vm-tournament-test.nix {
              pkgs = import f.inputs.nixpkgs { inherit system; overlays = [ (import f.inputs.rust-overlay) ]; };
              daemonLibp2p = (builtins.getFlake (builtins.getEnv "LAN_BINARY")).packages.${system}.daemon-libp2p;
              releaseControl = builtins.getEnv "LAN_RESTART_CHECK" == "1" && builtins.getEnv "LAN_BINARY" != builtins.getEnv "LAN_FLAKE";
              loadNote = builtins.getEnv "LAN_RUN";
              parity = builtins.getEnv "LAN_PROFILE";
              probeLinks = true;
              checkRestartLookups = builtins.getEnv "LAN_RESTART_CHECK" == "1";
              recordPeerBytes = compare;
              arms = if builtins.getEnv "LAN_SMOKE" == "1" || compare
                then [ "direct" "full" "restarted" ]
                else [ "direct" "none" "half" "full" "restarted" "frozen" ];
              runs = if builtins.getEnv "LAN_SMOKE" == "1" then 1 else 3;
            }')
        dest="evidence/lan-parity/$LAN_RUN/$profile"
        mkdir -p "$dest"
        cp "$out/results.json" "$out/results.txt" "$dest/"
        cat "$dest/results.txt"
    done

# `variant`: `wg` = 20 ms LAN, `small`/`large` = other closures, `bloom` suffixes = Bloom
# holdings. `flake` pins the code, e.g. "git+file://$PWD?rev=<sha>" for an older commit.
# Run the nix-p2p vs direct KVM tournament and keep results in `evidence`.
vm-tournament variant="" flake="." evidence="evidence/task-340": _headroom
    #!/usr/bin/env bash
    set -euo pipefail
    attr=vm-tournament{{ if variant == "" { "" } else { "-" + variant } }}
    load_before=$(cat /proc/loadavg)
    if [[ "$attr" == vm-tournament-lan-sample ]]; then
        # Always measure a fresh sample, pinned to a committed daemon.
        export NIX_P2P_VM_RUN="lan-$(date -u +%s%N)-$$"
        export NIX_P2P_LAN_SAMPLE=1
    else
        export NIX_P2P_LAN_SAMPLE=0
    fi
    if [[ -n "${NIX_P2P_VM_RUN:-}" ]]; then
        # A distinct loadNote forces fresh timing samples without removing any
        # shared store paths. The comparison job runs the default mpv workload.
        [[ "$attr" == vm-tournament || "$attr" == vm-tournament-lan-sample ]]
        export TOURNAMENT_FLAKE={{quote(flake)}}
        if [[ "$TOURNAMENT_FLAKE" == . ]]; then
            export TOURNAMENT_FLAKE="git+file://$PWD?rev=$(git rev-parse HEAD)"
        fi
        out=$(nix build -L --no-link --print-out-paths --impure --expr '
            let
              f = builtins.getFlake (builtins.getEnv "TOURNAMENT_FLAKE");
              system = "x86_64-linux";
            # Use one measurement harness for both revisions, including fixes
            # to the probe that the older revision does not yet contain.
              sample = builtins.getEnv "NIX_P2P_LAN_SAMPLE" == "1";
            in import ./nixos/vm-tournament-test.nix ({
              pkgs = import f.inputs.nixpkgs {
                inherit system;
                overlays = [ (import f.inputs.rust-overlay) ];
              };
              daemonLibp2p = f.packages.${system}.daemon-libp2p;
              loadNote = builtins.getEnv "NIX_P2P_VM_RUN";
              probeLinks = true;
            } // (if sample then {
              arms = [ "direct" "none" "full" ];
              runs = 1;
            } else {}))')
    else
        out=$(nix build -L --no-link --print-out-paths "{{ flake }}#${attr}")
    fi
    dest="{{ evidence }}/$(date -u +%Y%m%dT%H%M%SZ)-${attr}"
    mkdir -p "${dest}"
    cp "${out}/results.json" "${out}/results.txt" "${dest}/"
    # The store output may be garbage-collected later; keep the daemon journals.
    for log in "${out}"/*.log; do gzip -c "${log}" > "${dest}/$(basename "${log}").gz"; done
    printf 'before %s\nafter %s\n' "${load_before}" "$(cat /proc/loadavg)" > "${dest}/host-loadavg.txt"
    printf '%s\n' "${out}" > "${dest}/out-path.txt"
    cat "${dest}/results.txt"
    echo "wrote ${dest}"

# Re-derive the value-thesis verdict from the raw CDN+peer captures (fail-closed).
value-thesis: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/value_thesis.py finalize

# Prove the value-thesis finalizer fail-closed guards bite (mutation self-test; fast).
value-thesis-self-test: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/value_thesis.py finalize --self-test

# The S3/S4 measurement instrument (task-9): runs an identical scripted workload
# with-daemon vs without-daemon over the task-5 Pod seam and emits a
# machine-readable egress + p95 + gap-histogram report, with each oracle proven
# to bite by mutation. The counting rule it freezes lives next to the code in
# scripts/MEASUREMENT_COUNTING_RULE.md. Full-tier fixtures + the fail-closed
# check-fixtures gate (via the harness). SLOW tier: container runs are minutes.
# WAVE-1 SCOPE: this measures the INSTRUMENT (offload is ~0 with no p2p yet).
# Run the egress/latency/gap measurement and emit the report (S3/S4).
measure *ARGS: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/measure.py {{ ARGS }}

# The S5 scale-sweep instrument (task-18): runs the real system at N over the
# axes that exist - concurrent clients, proxy-chain depth, and the client
# concurrency knobs {1,16,128} - samples per-node peak RSS (VmHWM), fds and
# latency, fits O(1)/O(log n)/O(n)/O(n log n)/O(n^2) via scripts/scalefit.py and
# extrapolates to 10/100/1000 with confidence intervals. Every extrapolated
# number is structurally labelled a model output and a superlinear fit is a RED
# FLAG printed first; the honesty rules are asserted, and a violating report
# fails the run. Each point is run 3x (--repeats) and the replicates are fitted
# as separate observations: single-draw sweeps picked a DIFFERENT growth class
# for the same metric on consecutive runs. SLOW tier: ~12 minutes of container
# runs at the default grid (the fast-tier half is the CI gate
# `just script scale_sweep --self-test`). Cleans up label-scoped, like `e2e-clean`,
# on exit and SIGTERM.
# Run the S5 scale sweep and emit the fitted/extrapolated report.
scale-sweep *ARGS: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/scale_sweep.py {{ ARGS }}

# CURRENTLY REFUSES (exit non-zero, before any pod): the swarm/speedup/size arms
# below ran on the removed iroh holder topology and are not yet ported to libp2p.
# `just discovery` (--discovery-only) still runs. Original design:
# The owner-goal profiling instrument (task-42): RAM / disk / latency /
# throughput / speedup over the p2p testbed. Two arms. (1) A real SWARM of n
# holder peers (n+1 daemon processes in one pod, each a peer provider) swept
# over 1,2,4,8,16 - the peer axis with REAL points, since two nodes cannot
# discriminate O(n) from O(n log n) - fitted by scripts/scalefit.py and
# extrapolated to 10/100/1000 as labelled MODEL OUTPUT. (2) A peers-ON vs
# peers-OFF speedup arm scored by the FROZEN counting rule (net-upstream-egress-v2,
# via measure.classify_run), over the 110 MiB payload so throughput is a real
# number. Every `*_bytes` key carries its unit - NarSize and FileSize are
# different units and the report refuses to name either one plain `_bytes`.
# (3) The task-65 SIZE and CONCURRENCY axes (scripts/sizeaxis.py): peak RSS
# against the SIZE of what a node holds and serves, over >= 5 distinct NAR sizes,
# fitted to a SLOPE WITH A CONFIDENCE INTERVAL for the holder and the fetcher
# separately - the axis TASK-61/TASK-62 gate their RSS criteria on, since a slope
# tested at one size is unfalsifiable. Plus k overlapping serves whose overlap is
# MEASURED at the holder (a point whose measured overlap is not k is INVALID), and
# a residency oracle that is NOT peak RSS: what the holder's blob store says it
# HOLDS. Its payloads are synthesised into a scratch cache and deleted with it.
# Full-tier fixtures + the fail-closed check-fixtures gate. SLOW tier: ~45
# minutes of container runs at the default grid (the fast-tier half is the CI
# gate `just script profile_p2p --self-test`, which covers sizeaxis too). Use
# `--skip-size` / `--skip-speedup` for a dev loop. Label-scoped cleanup on exit
# and SIGTERM.
# Do NOT run this concurrently with `e2e-scenario`/`measure`/`scale-sweep` unless each has its
# own NIX_P2P_E2E_RUN_ID and NIX_P2P_E2E_HOST_PORT_BASE: by default they share one
# podman label and would tear down each other's pods mid-run.
# Run the p2p profile (RAM/disk/latency/throughput/speedup) and emit the report.
profile *ARGS: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/profile_p2p.py {{ ARGS }}

# The task-91 closure-discovery arm of the profiler, ALONE. It is the profiler's
# only container-free arm - production still wires InMemoryDiscovery from config,
# so there is no peer-probing container path to run it over - which is why it does
# NOT depend on `fixtures-large` the way `profile` does. ~1 minute: it measures
# what finding the holders of a 200-path closure costs, one-at-a-time vs batched,
# at 0 ms and at the profiler's WAN RTT. Non-zero exit if the arm is INVALID.
# Measure closure-discovery cost, batched vs one-at-a-time (task-91).
discovery: _toolchain _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/profile_p2p.py --discovery-only

# The TASK-206 shaped-libp2p connectivity proof: runs the REAL libp2p
# discover->fetch->serve between two swarm nodes whose kad/stream traffic
# traverses a `tc netem`-shaped veth pair (real RTT + bandwidth cap), and proves
# the fetched NAR is BYTE-IDENTICAL + BLAKE3-verified over that shaped link - not
# secretly loopback. Reuses the TASK-70 netns/veth/tc substrate and the proven
# `shaped_link.assert_shaping` oracle (injected RTT recovered, fetch throughput
# near the cap, UNSHAPED negative control measurably faster). All shaping stays on
# the measurement surface (check_shaping_out_of_daemon green). Needs userns caps
# (`unshare -Urn`). `--self-test` runs the hermetic parse/verdict biting checks.
# Run the shaped-libp2p connectivity proof (TASK-206).
shaped-libp2p *ARGS: _toolchain _python
    cargo build --locked -p fabric-libp2p --example shaped_probe
    "${NIX_P2P_PYTHON}/bin/python3" scripts/shaped_libp2p.py {{ ARGS }}

# The TASK-209 shaped-kad-DISCOVERY proof + RTT sweep: extends shaped-libp2p from 2
# nodes to a 3-node kad topology (bootstrap B + provider P in ns A; consumer C in
# ns B) so the DISCOVER half - kad `get_providers` + peer-routing `get_closest_peers`
# - ALSO crosses the shaped veth, not just the fetch. C knows ONLY the bootstrap and
# resolves the provider purely through the DHT (AC#9), then fetches BYTE-IDENTICAL.
# Reuses the same netns/veth/tc substrate and the proven `shaped_link.assert_shaping`
# oracle. `--sweep` sweeps the injected one-way delay to find the RTT at which kad
# discovery misses its 10s query_timeout; `--self-test` runs the hermetic mutation
# checks. Needs userns caps (`unshare -Urn`).
# Run the shaped-kad-discovery proof / RTT sweep (TASK-209).
shaped-kad *ARGS: _toolchain _python
    cargo build --locked -p fabric-libp2p --example shaped_kad_probe
    "${NIX_P2P_PYTHON}/bin/python3" scripts/shaped_kad.py {{ ARGS }}

# Reuses the e2e Pod seam (scripts/e2e_harness.py) as its driver and asserts the
# two operator oracles - the daemon's per-substitution log story (AC#1) and the
# fallback-served-by-request-counts proof (AC#2) - then emits its FRICTION
# manifest. Full-tier fixtures + the e2e image, so it shares e2e's SLOW tier and
# fail-closed preflight gate.
# J1 operator journey (task-6): substitute through the daemon, then lose it.
journey: _headroom _python fixtures-large
    "${NIX_P2P_PYTHON}/bin/python3" scripts/journey.py

# TASK-155: capture the decentralized-content-discovery-v1 evidence (runs the s7-libp2p
# arms + AC#9 guard + TASK-126 anchor, and captures the s7 pod netns to a pcap). Needs
# rootless podman + host tcpdump/nsenter; writes raw captures ONLY (no verdict).
discovery-evidence-capture out="artifacts/decentralized-content-discovery": _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/decentralized_discovery_evidence.py --capture --out {{ quote(out) }}

# Finalize the captured discovery evidence: re-derive the verdict from the raw captures
# (recount checks, reparse the pcap, re-check the frozen golden) and write the tracked
# artifacts/decentralized-content-discovery-v1.json. Fails closed.
discovery-evidence-finalize out="artifacts/decentralized-content-discovery": _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/decentralized_discovery_evidence.py --finalize --out {{ quote(out) }}

# Re-verify the tracked discovery artifact against its on-disk raw captures (hash match).
discovery-evidence-verify out="artifacts/decentralized-content-discovery": _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/decentralized_discovery_evidence.py --verify --out {{ quote(out) }}

# ---- TASK-253 profiling & benchmark toolchain (INSTRUMENTATION, not the value thesis) ----
# The bench and profile recipes target the claim/hold-query WIRE CODEC (daemon-core/src/claim.rs) - the
# frozen format the PRIMARY libp2p discovery+serve path speaks (consumed by daemon-libp2p;
# NOT the deprioritized iroh path). They produce NO policy evidence, NO PRD success claim,
# and gate nothing (owner: this is TASK-253, explicitly not TASK-237). Every derived number
# they emit is an INTEGER (counts/byte totals); raw tool JSON is kept verbatim. Run cost is
# BOUNDED and documented per recipe - the box is SHARED, so none of these is a soak or a
# parallel farm. Tool choices + the perf privilege note live in docs/profiling.md.

# Claim-wire benchmarks, two independent instruments. BOUNDED: criterion runs
# sample_size=20 / 2s measure / 0.5s warmup (the harness's bounded() config);
# hyperfine --warmup 2 --runs 10, each invocation --iters 20000. JSON goes under
# artifacts/profiling/ for a later report layer.
# Compare stream throughput and idle CPU on HEAD and STREAM_BASE in temporary trees.
bench-stream: _toolchain _headroom _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/bench_stream.py

# Criterion in-process microbench of the libp2p claim-wire codec (per-op estimate).
bench-criterion: _toolchain
    cargo bench --locked -p daemon-core --bench claim_wire

# Hyperfine whole-process wall-clock A/B of the claim-wire codec, small vs large payload.
bench-hyperfine: _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p artifacts/profiling
    cargo build --locked --release -p daemon-core --example claim_wire_load
    bin="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/claim_wire_load"
    hyperfine --warmup 2 --runs 10 \
        --export-json artifacts/profiling/hyperfine-claim-wire.json \
        -n small "${bin} --iters 20000 --payload small" \
        -n large "${bin} --iters 20000 --payload large"

# CPU-attribute the libp2p claim-wire codec. PRIMARY: cargo-flamegraph (perf) - a real
# flamegraph of the release example, written to artifacts/profiling/flamegraph.svg. perf
# needs kernel.perf_event_paranoid <= 2 for the unprivileged USER-SPACE sampling this uses
# (our attribution is user-space; kernel frames need <= 1). If perf is unavailable or too
# restricted, FALL BACK to valgrind/callgrind (privilege-independent) and say so - a precise
# "perf needs X, used callgrind" is the honest outcome, never a faked flamegraph. BOUNDED:
# perf run --iters 400000 (~1-2s of samples); callgrind --iters 4000 (callgrind is ~50x slower).
# CPU-flamegraph the libp2p claim-wire codec (perf; valgrind/callgrind fallback).
profile-cpu: _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p artifacts/profiling
    cargo build --locked --release -p daemon-core --example claim_wire_load
    bin="${CARGO_TARGET_DIR:-$PWD/target}/release/examples/claim_wire_load"
    paranoid="$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 99)"
    use_callgrind=0
    if command -v flamegraph >/dev/null 2>&1 && [ "${paranoid}" -le 2 ]; then
        echo "profile-cpu: perf_event_paranoid=${paranoid} (<=2) -> cargo-flamegraph (user-space perf)"
        if flamegraph -o artifacts/profiling/flamegraph.svg -- "${bin}" --iters 400000 --payload large; then
            echo "profile-cpu: flamegraph -> artifacts/profiling/flamegraph.svg"
        else
            echo "profile-cpu: perf/flamegraph failed at runtime; falling back to callgrind" >&2
            use_callgrind=1
        fi
        # perf writes a multi-hundred-MB perf.data next to the CWD; drop it (the SHARED box is
        # disk-tight) - the flamegraph.svg is the kept artifact.
        rm -f perf.data perf.data.old
    else
        echo "profile-cpu: perf unavailable or perf_event_paranoid=${paranoid} (>2) -> valgrind/callgrind fallback" >&2
        use_callgrind=1
    fi
    if [ "${use_callgrind}" -eq 1 ]; then
        valgrind --tool=callgrind \
            --callgrind-out-file=artifacts/profiling/callgrind.out \
            "${bin}" --iters 4000 --payload large
        echo "profile-cpu: CPU attribution in artifacts/profiling/callgrind.out"
        echo "profile-cpu: view with 'callgrind_annotate artifacts/profiling/callgrind.out' (no flamegraph: perf sampling unavailable)"
    fi

# ALLOCATION-profile the libp2p claim-wire codec via dhat - the RAM oracle that is BETTER
# than peak RSS (it counts what the codec actually allocates, total and at-peak, not the
# process high-water mark; the existing serve-budget residency oracle is untouched). Builds
# the example with --features dhat-heap (dhat's global allocator), runs a BOUNDED --iters
# 2000 (dhat instruments every allocation, ~10-50x slower; the per-op allocation profile is
# iteration-count-independent, so a small run suffices). Prints an integer alloc summary and
# writes dhat-heap.json under artifacts/profiling/ (view at https://nnethercote.github.io/dh_view/dh_view.html).
# Allocation-profile the libp2p claim-wire codec via dhat (an oracle better than peak RSS).
profile-ram: _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p artifacts/profiling
    cargo build --locked -p daemon-core --example claim_wire_load --features dhat-heap
    bin="${CARGO_TARGET_DIR:-$PWD/target}/debug/examples/claim_wire_load"
    # dhat writes dhat-heap.json to CWD; run inside artifacts/profiling so it lands there.
    ( cd artifacts/profiling && "${bin}" --iters 2000 --payload large )
    echo "profile-ram: allocation profile in artifacts/profiling/dhat-heap.json"

# TASK-329: lan-share overhead in rootless podman, offline. Nix -> testproxy (direct), ->
# upstream-only daemon (control), and -> lan-share daemon-libp2p first (prio 10, testproxy 50)
# with the LAN peer absent / healthy / busy / unreachable (SIGSTOPped), over a small and a
# 50k-entry /nix/store and a concurrency sweep including 16. The testproxy is shaped to a WAN
# and the shaping is asserted. Quick grid ~20 min; `--full` for the wide one; `--self-test`
# is a CI gate (`just script lan_overhead --self-test`). Writes artifacts/lan-overhead/<run>/. Uses its own podman label
# (`--clean` removes it), but do NOT run it concurrently with e2e/profile/scale-sweep: they
# compete for the CPU the numbers depend on. Fails when an arm is slower than direct beyond
# max(5%, 10 ms, direct's repeat spread), or when direct or any point is missing, invalid or
# failed a realise. `--arm` subsets are diagnostic, not a qualification pass.
# Profile lan-share overhead and first-priority stalls in podman (TASK-329).
# Loaded variant: the same gate with N host CPU burners (stress-ng when present),
# so the no-penalty margins are asserted under load, not only idle.
lan-overhead-loaded cpus="28": _headroom _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/lan_overhead.py --load {{cpus}}

lan-overhead *ARGS: _headroom _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/lan_overhead.py {{ARGS}}

# Live-host overhead of the RUNNING local daemon versus the public cache - no root, no
# containers. `narinfo`: cold-narinfo latency (direct / upstream-only control / daemon) plus a
# concurrency sweep. `realise`: Nix-level closure A/B into private chroot stores under
# ~/.cache/nix-p2p-live-overhead (several hundred MiB per root). `hitrate`: peer-hit counts
# from the daemon journal. Reports only; gates nothing.
# Rationale and limits: scripts/live_overhead.py and docs/profiling.md.
# Measure the deployed daemon's overhead vs cache.nixos.org (e.g. `just live-overhead narinfo`).
live-overhead *ARGS: _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/live_overhead.py {{ARGS}}

# TASK-545 runs against the Git index. Stage local changes before testing.
security-mutations profile="full": _toolchain _python
    "${NIX_P2P_PYTHON}/bin/python3" scripts/security_mutations.py {{profile}}

# Check the lifecycle oracle against a disposable authorization regression.
fuzz-lifecycle-control:
    nix develop .#fuzz -c bash scripts/fuzz_lifecycle_control.sh

# Reduced ownership models with a mandatory lost-permit control (TASK-546).
security-loom depth="mr": _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    export MODEL_DEPTH="{{depth}}" CARGO_PROFILE_TEST_DEBUG=0
    run=(cargo test --locked --manifest-path security/concurrency/Cargo.toml --test ownership)
    log=$(mktemp)
    trap 'rm -f -- "$log"' EXIT
    if "${run[@]}" planted_leak -- --ignored --exact >"$log" 2>&1 || ! grep -Fq 'lost global reservation' "$log"; then
        tail -40 "$log"
        exit 1
    fi
    echo "Loom detected the missing cleanup. Exploring $MODEL_DEPTH interleavings."
    "${run[@]}" -- --test-threads=1 | tee "$log"
    grep -Fq '3 passed; 0 failed; 1 ignored' "$log"

# TASK-544 runs with the headless Alloy CLI in its own pinned shell.
security-alloy:
    nix develop .#alloy -c python3 scripts/security_alloy.py

# TASK-547. Linux confinement probe against the shared cache reader.
security-capability: _toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    log=$(mktemp)
    trap 'rm -f -- "$log"' EXIT
    timeout 10m cargo test --locked --release --manifest-path security/capability/Cargo.toml --test cache -- --nocapture --test-threads=1 | tee "$log"
    grep -Fq '3 passed; 0 failed; 0 ignored' "$log"

# TASK-548. Change only the final VM check derivation for each scheduled run.
security-fairness:
    #!/usr/bin/env bash
    set -euo pipefail
    export FAIRNESS_RUN="${CI_PIPELINE_ID:-local}"
    nix build -L --no-link --impure .#security-fairness-vm

# Isolated nightly driver and synthetic inputs only.
security-flows:
    nix develop .#flows -c bash security/flows/run.sh

# Block on the actual disclosure behavior without running graph extraction.
security-disclosure-oracle:
    nix develop .#flows -c bash security/flows/run.sh oracle

# Licensed GitLab pilot, restricted to the generated disclosure crate.
security-codeql:
    nix develop .#codeql -c bash security/flows/codeql.sh
