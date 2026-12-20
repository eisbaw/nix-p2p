#!/usr/bin/env bash
# TASK-549. Both the injected bug and its ASan build stay in a private copy.
set -euo pipefail
: "${NIX_P2P_FUZZ_TOOLCHAIN:?use just fuzz-lifecycle-control}"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
git checkout-index --all --prefix="$tmp/"
cd "$tmp"
export CARGO_TARGET_DIR="$tmp/target"
source_file=fabric-libp2p/src/swarm.rs
seed=fuzz/corpus/peer_lifecycle/unknown-relay
test "$(grep -c 'ConnectionRoute::RelayedUnknown => false,' "$source_file")" = 1
cp "$source_file" pristine
sed -i 's/ConnectionRoute::RelayedUnknown => false,/ConnectionRoute::RelayedUnknown => true,/' "$source_file"
run_case() {
    cargo fuzz run --fuzz-dir fuzz peer_lifecycle "$1" -- -runs=1 >case.log 2>&1
}
expect_rejection() {
    if run_case "$1" || ! grep -Fq 'exact route authorization' case.log; then
        tail -40 case.log
        echo 'Missing expected route-authorization failure' >&2
        exit 1
    fi
}
expect_clean() {
    run_case "$1" || { tail -40 case.log; exit 1; }
}
expect_rejection "$seed"
# Shrink the planted trace to the dial and establishment. Check both single
# deletions to prove 1-minimality, then replay on the restored build.
dd if="$seed" of=repro bs=1 skip=3 count=2 status=none
expect_rejection repro
for offset in 0 1; do
    dd if=repro of=single bs=1 skip="$offset" count=1 status=none
    expect_clean single
done
echo "Rejected unknown relay. Minimal replay bytes: $(od -An -tx1 repro)"
cp pristine "$source_file"
expect_clean repro
expect_clean "$seed"
echo 'Restored production code passed both traces'
