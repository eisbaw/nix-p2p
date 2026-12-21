#!/usr/bin/env bash
# Licensed Linux runner. Keep the database, raw output and caches private.
set -euo pipefail
umask 077
root=$PWD
tmp=$(mktemp -d)
report="$root/artifacts/codeql-disclosure.txt"
mkdir -p artifacts
echo "pilot=codeql-2.27.7" > "$report"
finish() {
    echo "exit=$? elapsed_seconds=$SECONDS" >> "$report"
    rm -rf -- "$tmp"
}
trap finish EXIT
mkdir -p "$tmp/tool" "$tmp/query" "$tmp/home"
tar -xzf "$PARALEGAL_ARCHIVE" --strip-components=1 -C "$tmp/tool"
tar --zstd -xf "$CODEQL_ARCHIVE" -C "$tmp"
python3 security/flows/prepare.py "$tmp/probes"
cat security/flows/channel_control.rs >> "$tmp/probes/src/lib.rs"
cp security/flows/Cargo.lock "$tmp/probes/"
cp security/flows/{Disclosure.ql,qlpack.yml} "$tmp/query/"
cd "$tmp"
# Supply the NixOS loader for the pinned bundle's dynamically linked launchers.
for bin in codeql/tools/linux64/{java/bin/java,java/lib/jspawnhelper,runner,runner-linux} codeql/rust/tools/linux64/{autobuild,extractor}; do
    patchelf --set-interpreter "$CODEQL_LOADER" "$bin"
done
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export HOME="$tmp/home" CARGO_TARGET_DIR="$tmp/target" CARGO_BUILD_JOBS=1
export RUSTUP_HOME="$tmp/rustup" RUSTUP_TOOLCHAIN=nightly-2026-08-07-x86_64-unknown-linux-gnu RUSTUP_AUTO_INSTALL=0
mkdir -p "$RUSTUP_HOME/toolchains"
ln -s "$(rustc --print sysroot)" "$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN"
rustup show active-toolchain
rustup which cargo
export PATH="$tmp/codeql:$PATH"
export JAVA_TOOL_OPTIONS="-XX:ActiveProcessorCount=1"
cargo test --locked --manifest-path probes/Cargo.toml --lib -- | tee oracle
grep -q 'test result: ok. 2 passed;' oracle
export CARGO_NET_OFFLINE=true
codeql version
start=$(date +%s%3N)
codeql database create db --language=rust --source-root=probes --build-mode=none --threads=1
built=$(date +%s%3N)
echo "extraction_ms=$((built - start))" >> "$report"
codeql query run --database=db query/Disclosure.ql --output=results.bqrs --threads=1 --ram=6144
codeql bqrs decode results.bqrs --format=csv --output=results.csv
echo "query_and_decode_ms=$(($(date +%s%3N) - built))" >> "$report"
python3 "$root/security/flows/score.py" results.csv | tee -a "$report"
