#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
report=$PWD/artifacts/disclosure.txt
mkdir -p artifacts "$tmp/tool"
mode=${1:-paralegal}
[[ "$mode" == paralegal || "$mode" == oracle ]] || exit 2
echo "pilot=$mode" > "$report"
finish() {
    echo "exit=$? elapsed_seconds=$SECONDS" >> "$report"
    rm -rf -- "$tmp"
}
trap finish EXIT
tar -xzf "$PARALEGAL_ARCHIVE" --strip-components=1 -C "$tmp/tool"
python3 security/flows/prepare.py "$tmp/probes"
cp security/flows/Cargo.lock "$tmp/probes/"
mkdir -p "$tmp/tool/crates/policy/src/bin"
cp security/flows/policy.rs "$tmp/tool/crates/policy/src/bin/nix_disclosure.rs"
cd "$tmp"
export CARGO_TARGET_DIR="$tmp/target" CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2
# Upstream Linux build scripts locate LLVM through the rustup layout.
export RUSTUP_HOME="$tmp/rustup" RUSTUP_TOOLCHAIN=nightly-2026-04-20
mkdir -p "$RUSTUP_HOME/toolchains"
ln -s "$(rustc --print sysroot)" "$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN"
export LD_LIBRARY_PATH="$(rustc --print sysroot)/lib:${LD_LIBRARY_PATH:-}"
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
oracle() {
    cargo test --locked --manifest-path probes/Cargo.toml --lib -- --exact tests::disclosure_oracle
}
# Remove default redaction only in the synthetic crate. Require the exact
# failed assertion so a compilation or environment failure cannot count.
cp probes/src/lib.rs pristine
sed -i 's/PrivacyPolicy::default().store_path(path)/path.to_owned()/' probes/src/lib.rs
if oracle >negative.log 2>&1 || ! grep -Fq 'default rendering exposed the synthetic path' negative.log; then
    echo "Missing expected redaction failure" >&2
    tail -25 negative.log >&2
    exit 1
fi
echo 'The oracle rejected the planted disclosure.'
cp pristine probes/src/lib.rs
oracle | tee "$tmp/oracle"
grep -q "test result: ok. 1 passed;" "$tmp/oracle"
echo 'oracle=passed' >> "$report"
if [[ "$mode" == oracle ]]; then exit 0; fi
cargo build --locked --manifest-path tool/Cargo.toml -p cargo-paralegal-flow -p paralegal-flow --bins
cargo build --locked --manifest-path tool/Cargo.toml -p paralegal-policy --bin nix_disclosure
export CARGO_NET_OFFLINE=true
nix_disclosure "$tmp/probes" | tee "$tmp/output" || status=$?
grep '^RESULT ' "$tmp/output" >> "$report"
exit "${status:-0}"
