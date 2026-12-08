#!/usr/bin/env bash
# Coverage-guided fuzz driver (TASK-296 AC#1). Run via `just fuzz [target...]`,
# which enters `nix develop .#fuzz` (nightly + cargo-fuzz) first. See fuzz/README.md.
#
# For each target: build once with ASan, then fuzz for FUZZ_SECONDS with the
# committed seeds (fuzz/corpus/<target>/, read-only) plus a git-ignored growing
# corpus (fuzz/corpus-gen/<target>/). Non-masking: every target runs, and the
# script exits 1 if ANY target crashed or failed to build.
set -uo pipefail

cd "$(dirname "$0")/.."

if [ -z "${NIX_P2P_FUZZ_TOOLCHAIN:-}" ]; then
    echo "fuzz.sh: run inside 'nix develop .#fuzz' (use 'just fuzz')" >&2
    exit 2
fi
case "$(rustc -V)" in
    *nightly*) ;;
    *) echo "fuzz.sh: rustc is not nightly: $(rustc -V)" >&2; exit 2 ;;
esac

seconds="${FUZZ_SECONDS:-60}"
# libFuzzer's own per-input timeout: a slow input is a finding (DoS), not noise.
per_input_timeout="${FUZZ_INPUT_TIMEOUT:-10}"
# RSS cap per fuzz process (MiB): an input that makes a decoder allocate past this
# is reported as an out-of-memory crash (the decompression-bomb class).
rss_limit="${FUZZ_RSS_MB:-2048}"

if [ "$#" -gt 0 ]; then
    targets=("$@")
else
    mapfile -t targets < <(cargo fuzz list --fuzz-dir fuzz)
fi

# The committed seed dir per target. Two targets share/rename an existing proptest
# corpus: narinfo_to_raw reads the narinfo seeds; the libFuzzer multiaddr target
# takes the BINARY wire form, while corpus/multiaddr_lan_provenance/ holds the
# proptest harness's TEXT seeds.
seeds_for() {
    case "$1" in
        narinfo_to_raw) echo fuzz/corpus/narinfo ;;
        multiaddr_lan_provenance) echo fuzz/corpus/multiaddr_lan_provenance_bin ;;
        *) echo "fuzz/corpus/$1" ;;
    esac
}

rc=0
for target in "${targets[@]}"; do
    # Build first (cached after the first target) so compile time is never charged
    # to the fuzzing time box.
    if ! cargo fuzz build --fuzz-dir fuzz "${target}"; then
        echo "FUZZ BUILD FAIL: ${target}" >&2
        rc=1
        continue
    fi
    gen="fuzz/corpus-gen/${target}"
    seeds="$(seeds_for "${target}")"
    mkdir -p "${gen}" "${seeds}"
    echo "== cargo fuzz run ${target} (${seconds}s) =="
    if ! cargo fuzz run --fuzz-dir fuzz "${target}" "${gen}" "${seeds}" -- \
        -max_total_time="${seconds}" \
        -timeout="${per_input_timeout}" \
        -rss_limit_mb="${rss_limit}" \
        -print_final_stats=1; then
        echo "FUZZ FAIL: ${target} - reproducer in fuzz/artifacts/${target}/ (see fuzz/README.md)" >&2
        rc=1
    fi
done
if [ "${rc}" -eq 0 ]; then
    echo "fuzz: all targets OK (${seconds}s each, coverage-guided)"
else
    echo "fuzz: FAILURES above" >&2
fi
exit "${rc}"
