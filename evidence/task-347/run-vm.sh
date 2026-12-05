#!/run/current-system/sw/bin/bash
# Sequential, load-gated VM tournaments at the committed HEAD (or REV).
# Usage: run-vm.sh <dest-subdir> <variant>...   e.g. run-vm.sh iter quick-small-none
set -u
cd "$(dirname "$0")/../.."
rev=${REV:-$(git rev-parse HEAD)}
dest_sub=$1; shift
max_load=${MAX_LOAD:-12}
wait_load() {
  until awk -v m="$max_load" '{exit !($1 < m)}' /proc/loadavg; do sleep 30; done
}
for v in "$@"; do
  # Build first (CPU-heavy), then wait for a quiet host, then run the test itself.
  nix build --no-link "git+file://$PWD?rev=$rev#daemon-libp2p" || echo "build failed"
  wait_load
  echo "=== $v rev $rev start $(date -u +%FT%TZ) load $(cat /proc/loadavg)"
  nix develop -c just vm-tournament "$v" "git+file://$PWD?rev=$rev" "evidence/task-347/$dest_sub" \
    || echo "=== $v FAILED"
  dest=$(ls -d "evidence/task-347/$dest_sub"/*-vm-tournament* | tail -1)
  out=$(cat "$dest/out-path.txt" 2>/dev/null) && for f in consumer-nix-p2p.log peer-nix-p2p.log; do
    [ -f "$out/$f" ] && gzip -c "$out/$f" > "$dest/$f.gz"
  done
  echo "=== $v end $(date -u +%FT%TZ) load $(cat /proc/loadavg)"
done
echo "exit=0"
