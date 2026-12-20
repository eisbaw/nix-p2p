#!/usr/bin/env bash
# TASK-539. Build outside the cgroup so the limits measure test processes, not rustc.
set -euo pipefail
cd "$(dirname "$0")/.."
mode=${1:-mr}
out="$PWD/artifacts/resource-lifecycle"
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

case "$mode" in
    mr|mutation) cases=32; seed=539 ;;
    stress) cases=2048; seed=${CI_PIPELINE_ID:-539} ;;
    *) echo "usage: resource-lifecycle.sh mr|stress|mutation" >&2; exit 2 ;;
esac
seed=${RESOURCE_SEED:-$seed}
[[ $seed =~ ^[0-9]{1,18}$ ]] || exit 2

build() {
    cargo test --locked --lib -p "$1" --no-run --message-format=json-render-diagnostics |
        grep -o '"executable":"[^"]*"' | tail -n 1 | cut -d'"' -f4
}

run_case() {
    local binary=$1 name=$2 phase=$3 status=0
    local log="$tmp/$phase.log" evidence="$out/$phase.txt"
    printf 'profile=%s seed=%s cases=%s test=%s\n' "$mode" "$seed" "$cases" "$name" >"$evidence"
    local start=$SECONDS
    # The only generated data is numeric. Keep the minimized counterexample
    # without publishing paths, environment or arbitrary process output.
    PROPTEST_RNG_SEED="$seed" PROPTEST_CASES="$cases" PROPTEST_DISABLE_FAILURE_PERSISTENCE=1 \
        timeout --kill-after=5s 240s "$binary" "$name" --include-ignored --test-threads=1 >"$log" 2>&1 || status=$?
    printf 'status=%s elapsed_seconds=%s\n' "$status" "$((SECONDS-start))" >>"$evidence"
    sed -n '/^minimal failing input:/,/^[[:space:]]*successes:/p' "$log" |
        grep -E '^minimal failing input: (steps|actions|attempts) = \[$|^[][[:space:]0-9,()]+$' >>"$evidence" || true
    cat "$evidence"
    grep -qx 'running 1 test' "$log" || { echo "missing or ambiguous test $name" >&2; return 1; }
    if [[ $phase == mutation ]]; then
        if [[ $status != 101 ]] || ! grep -q 'serve reservation mismatch' "$log"; then
            echo 'mutant must fail the reservation assertion' >&2
            return 1
        fi
        echo 'detected planted reservation leak'
    elif [[ $status != 0 ]] || ! grep -q 'test result: ok. 1 passed;' "$log"; then
        tail -40 "$log" >&2
        return 1
    fi
}

suite() {
    run_case "$fabric" resource_lifecycle_streams streams
    run_case "$fabric" security_egress_sec91_attempt_cleanup sec91
    run_case "$fabric" resource_lifecycle_relays relay
    run_case "$daemon" resource_lifecycle_decoders decoders
}

if [[ $mode == mutation ]]; then
    # Only mutate an isolated copy of the exact checked-in candidate.
    mkdir "$tmp/source"
    git archive HEAD | tar -x -C "$tmp/source"
    (
        cd "$tmp/source"
        # Cargo can reuse a newer mutant binary when the restored sources are older.
        export CARGO_TARGET_DIR="$tmp/mutant-target"
        file="fabric-libp2p/src/nar.rs"
        line='self.serves.fetch_sub(1, Ordering::AcqRel);'
        [[ $(grep -Fc "$line" "$file") == 1 ]]
        sed -i '/self\.serves\.fetch_sub(1, Ordering::AcqRel);/d' "$file"
        run_case "$(build fabric-libp2p)" resource_lifecycle_streams mutation
    )
fi

fabric=$(build fabric-libp2p)
daemon=$(build daemon-core)
if [[ $mode != stress ]]; then
    suite
    exit 0
fi

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export fabric daemon seed cases mode out tmp
export -f suite run_case
# shellcheck disable=SC2016 # Evaluate paths inside the new scope.
systemd-run --user --scope --quiet -p MemoryMax=512M -p TasksMax=128 bash -euo pipefail -c '
    group=/sys/fs/cgroup$(sed -n "s/^0:://p" /proc/self/cgroup)
    [[ $(<"$group/memory.max") == 536870912 && $(<"$group/pids.max") == 128 ]]
    [[ -r "$group/memory.peak" && -r "$group/pids.current" ]]
    if [[ ! -r "$group/pids.peak" ]]; then
        # Older kernels expose pids.current only. Mark sampled peaks explicitly.
        (
            high=0
            while true; do
                now=$(<"$group/pids.current")
                if (( now > high )); then high=$now; echo "$now" >"$tmp/tasks"; fi
                sleep 0.02
            done
        ) &
        sampler=$!
    fi
    record_peaks() {
        if [[ -n ${sampler:-} ]]; then
            kill "$sampler" || true
            wait "$sampler" || true
            tasks="sampled_peak_tasks=$(<"$tmp/tasks")"
        else
            tasks="peak_tasks=$(<"$group/pids.peak")"
        fi
        echo "peak_memory_bytes=$(<"$group/memory.peak") $tasks" | tee "$out/cgroup.txt"
    }
    trap record_peaks EXIT
    suite
'
