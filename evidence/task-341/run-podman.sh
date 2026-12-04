#!/run/current-system/sw/bin/bash
# After the tournament runner (pid $1) exits: e2e lan-custom scenarios, then lan-overhead,
# each started only at 1-min load < MAX_LOAD. Same worktree, so commit code first.
set -u
cd "$(dirname "$0")/../.."
while kill -0 "$1" 2>/dev/null; do sleep 30; done
max_load=${MAX_LOAD:-12}
wait_load() {
  until awk -v m="$max_load" '{exit !($1 < m)}' /proc/loadavg; do sleep 30; done
}
mkdir -p evidence/task-341/gates
wait_load
echo "=== e2e start $(date -u +%FT%TZ) rev $(git rev-parse --short HEAD) load $(cat /proc/loadavg)"
NIX_P2P_E2E_HOST_PORT_BASE=28080 nix develop -c just e2e "--only libp2p-lan-custom-build --only libp2p-lan-custom-private-bootstrap" \
  > evidence/task-341/gates/e2e-lan-custom.txt 2>&1; echo "=== e2e rc=$? load $(cat /proc/loadavg)"
for i in 1 2; do
  wait_load
  echo "=== lan-overhead $i start $(date -u +%FT%TZ) rev $(git rev-parse --short HEAD) load $(cat /proc/loadavg)"
  NIX_P2P_MIN_FREE_GIB=10 nix develop -c just lan-overhead > "evidence/task-341/gates/lan-overhead-$i.txt" 2>&1
  echo "=== lan-overhead $i rc=$? load $(cat /proc/loadavg)"
done
echo "exit=0"
