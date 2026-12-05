#!/run/current-system/sw/bin/bash
# After pid $1 exits: lan-overhead once, then graphviz 20 ms again (rev $2), load-gated.
set -u
cd "$(dirname "$0")/../.."
while kill -0 "$1" 2>/dev/null; do sleep 30; done
until awk '{exit !($1 < 12)}' /proc/loadavg; do sleep 30; done
echo "=== lan-overhead 3 start $(date -u +%FT%TZ) rev $(git rev-parse --short HEAD) load $(cat /proc/loadavg)"
NIX_P2P_MIN_FREE_GIB=10 nix develop -c just lan-overhead > evidence/task-341/gates/lan-overhead-3.txt 2>&1
echo "=== lan-overhead 3 rc=$? load $(cat /proc/loadavg)"
exec evidence/task-341/run-tournaments.sh "$2" after:small-wg
