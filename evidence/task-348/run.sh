#!/run/current-system/sw/bin/bash
# One VM tournament variant at the working tree, journals copied out of /nix/store at once
# (another session garbage-collects). Usage: run.sh <variant> <evidence-subdir>
set -u
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR=$HOME/.cache/nix-p2p-target-task348
variant=$1; sub=$2
# Build the daemon outside the shared measurement lock; only the measured run holds it.
nix build --no-link .#daemon-libp2p || echo "=== daemon build FAILED"
echo "=== $variant start $(date -u +%FT%TZ) rev $(git rev-parse --short HEAD) load $(cat /proc/loadavg)"
flock /tmp/nix-p2p-measure.lock nix develop -c just vm-tournament "$variant" . "evidence/task-348/$sub" || echo "=== $variant FAILED"
dest=$(ls -d "evidence/task-348/$sub"/*-vm-tournament* | tail -1)
out=$(cat "$dest/out-path.txt" 2>/dev/null) && for f in consumer-nix-p2p.log peer-nix-p2p.log; do
  [ -f "$out/$f" ] && gzip -c "$out/$f" > "$dest/$f.gz"
done
echo "=== $variant end $(date -u +%FT%TZ) load $(cat /proc/loadavg)"
echo "exit=0"
