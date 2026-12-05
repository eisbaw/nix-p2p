#!/run/current-system/sw/bin/bash
# After pid $1 exits: rerun the lan-custom-build e2e scenario, then the fix tournaments.
set -u
cd "$(dirname "$0")/../.."
while kill -0 "$1" 2>/dev/null; do sleep 30; done
until awk '{exit !($1 < 12)}' /proc/loadavg; do sleep 30; done
echo "=== e2e-build start $(date -u +%FT%TZ) rev $(git rev-parse --short HEAD) load $(cat /proc/loadavg)"
NIX_P2P_E2E_HOST_PORT_BASE=28080 nix develop -c just e2e "--only libp2p-lan-custom-build" \
  > evidence/task-341/gates/e2e-lan-custom-build-rerun.txt 2>&1; echo "=== e2e-build rc=$? load $(cat /proc/loadavg)"
exec evidence/task-341/run-tournaments.sh "$2" after:small after:small-wg after:small-wg100 after:mpv
