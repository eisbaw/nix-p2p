#!/usr/bin/env bash
# Run ONE structured (proptest) fuzz target, bounded, at a FREE seed (TASK-282 AC#4,
# TASK-296). The registry below is the single list of these targets: `just
# fuzz-smoke` runs every entry, CI runs one job per entry (FUZZ_PROPTEST matrix),
# and scripts/check-ci-fuzz.py fails when the two disagree.
#
#   scripts/fuzz_proptest.sh --list      names, one per line
#   scripts/fuzz_proptest.sh <name>      build, then run that target
#
# Cases: PROPTEST_CASES (default 20000) divided by the target's divisor, since the
# bao and async framing targets do far more work per case. Wall-clock cap per
# target: FUZZ_TIMEOUT (default 90 s), so a hang is a failure, not a stuck job.
#
# The test binary is run DIRECTLY, not through `cargo test`: cargo holds the shared
# target dir's lock for as long as it runs, so concurrent fuzz jobs on one runner
# would otherwise take turns for the whole fuzzing time instead of only the build.
set -uo pipefail

cd "$(dirname "$0")/.."

# name  crate  test-path  case-divisor
REGISTRY="
multiaddr_lan_provenance  fabric-libp2p fuzz::fuzz_multiaddr_lan_provenance                  1
nar_v4_decode_verified    fabric-libp2p fuzz::fuzz_nar_v4_decode_verified                    10
decode_provider_assertion peer-fabric   fuzz::fuzz_decode_provider_assertion                 1
narinfo_to_raw            daemon-core   fuzz::fuzz_narinfo_to_raw                            1
nar_response_framing      fabric-libp2p nar::framing_fuzz::fuzz_nar_response_framing         10
nar_serve_request_framing fabric-libp2p nar::framing_fuzz::fuzz_nar_serve_request_framing    40
"

if [ "$#" -ne 1 ]; then
    echo "usage: $0 --list | <target>" >&2
    exit 2
fi
if [ "$1" = "--list" ]; then
    awk 'NF { print $1 }' <<<"${REGISTRY}"
    exit 0
fi

read -r _ crate test divisor < <(awk -v n="$1" '$1 == n' <<<"${REGISTRY}")
if [ -z "${crate:-}" ]; then
    echo "fuzz_proptest: unknown target '$1' (see --list)" >&2
    exit 2
fi
cases=$(( ${PROPTEST_CASES:-20000} / divisor ))
timeout_s="${FUZZ_TIMEOUT:-90}"

# Build first, so a cold compile is never charged to the fuzzing time cap.
binary="$(cargo test --locked --lib -p "${crate}" --no-run --message-format=json \
    | grep -o '"executable":"[^"]*"' | tail -n 1 | cut -d'"' -f4)"
if [ -z "${binary}" ] || [ ! -x "${binary}" ]; then
    echo "fuzz_proptest: could not build the ${crate} lib test binary" >&2
    exit 1
fi

echo "== fuzz $1 (${crate} ${test}, ${cases} cases, ${timeout_s}s cap, free seed) =="
# Run from the crate dir, as `cargo test` would, so proptest can persist a
# failure's seed next to the source (proptest-regressions/), which CI keeps.
if ! (cd "${crate}" && PROPTEST_FREE_SEED=1 PROPTEST_CASES="${cases}" \
    timeout "${timeout_s}" "${binary}" "${test}" --ignored --exact --nocapture); then
    echo "FUZZ FAIL: $1 (crash, invariant violation or timeout - see above)" >&2
    exit 1
fi
