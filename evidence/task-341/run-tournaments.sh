#!/run/current-system/sw/bin/bash
# Sequential, load-gated VM tournaments. Usage: run-tournaments.sh <after-rev> side:variant...
# side is before (master d02c4d0) or after; variant "mpv" is the default attr.
set -u
cd "$(dirname "$0")/../.."
before_rev=d02c4d06ff1680f1d0a9174d0a237eab67663a27
after_rev=$1; shift
max_load=${MAX_LOAD:-12}
wait_load() {
  until awk -v m="$max_load" '{exit !($1 < m)}' /proc/loadavg; do sleep 30; done
}
for job in "$@"; do
  side=${job%%:*}; v=${job#*:}
  attr=$v; [ "$v" = mpv ] && attr=""
  rev=$before_rev; [ "$side" = after ] && rev=$after_rev
  # Build first (CPU-heavy), then wait for a quiet host, then run the test itself.
  nix build --no-link "git+file://$PWD?rev=$rev#daemon-libp2p" || echo "build $side failed"
  wait_load
  echo "=== $side $v start $(date -u +%FT%TZ) load $(cat /proc/loadavg)"
  nix develop -c just vm-tournament "$attr" "git+file://$PWD?rev=$rev" "evidence/task-341/$side" \
    || echo "=== $side $v FAILED"
  # Keep the daemon journals: the Nix output may be garbage collected.
  dest=$(ls -d "evidence/task-341/$side"/*-vm-tournament* | tail -1)
  out=$(cat "$dest/out-path.txt" 2>/dev/null) && for f in consumer-nix-p2p.log peer-nix-p2p.log; do
    [ -f "$out/$f" ] && gzip -c "$out/$f" > "$dest/$f.gz"
  done
done
echo "exit=0"
