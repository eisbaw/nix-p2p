---
id: TASK-347
title: Daemon's own upstream fetch is slower than direct
status: In Progress
assignee: []
created_date: '2026-12-05T02:16:00Z'
updated_date: '2026-12-15T12:59:00Z'
labels:
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-341: the 'none' arm (lan-share daemon, no peer holds anything) is 108-120% of direct cold in every VM tournament run, master included, and lan-overhead run 2 failed on narinfo p50 because the daemon's own upstream fetch took 100-155 ms against ~50 ms direct (no LAN holder, no head start). Find where the time goes between Nix -> daemon -> upstream (connection reuse, TLS/HTTP setup, narinfo cache path, rewrite, LAN lookup work on the request path) and remove it. Measure with lan-overhead (none/unreachable arms) and the VM tournament none arm, iterating cheaply (one repeat, few arms).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Cause identified with timing evidence
- [ ] #2 VM tournament 'none' arm within noise of direct cold and warm (graphviz and mpv)
- [ ] #3 lan-overhead narinfo p50 for none/unreachable within the gate in 3 of 3 runs
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
## Progress (agent)
Instrumentation: request_timing=debug target (daemon-core): UPSTREAM-SEND (reused/stale_pooled/connect_ms/tls_ms/headers_ms), NARINFO-CACHE-MISS (read/inner/install ms), NARINFO-SERVE (fetch/total ms), NAR-HEADERS. lan_overhead.py and vm-tournament set RUST_LOG=info,narinfo_race=debug,request_timing=debug. NB: before master df0db9c init_tracing dropped every target=debug directive, so NARINFO-RACE lines cited from runs after a289631 never existed; merged master.
lan-overhead (direct/control/unreachable, load 9.5-10): narinfo p50 61-68 vs direct 70-93, not reproduced; every upstream send is a fresh connection there because testproxy answers Connection: close (connect_ms=0 on the bridge), so lan-overhead cannot show keep-alive effects.
VM quick-small-none at 2545829 (before, load 10.3->20.5 during): none 102%/114% (cold/warm). Pool works: 73 of 86 upstream sends reused, 12 fresh narinfo connects (connect_ms ~49 = 1 RTT, same as Nix direct). Per-request daemon overhead ~0 (NARINFO-SERVE fetch_ms = upstream headers_ms). But consumer daemon CPU 895/798 ms per cold/warm realise vs 50/119 ms in the direct arm, and only 1 'LAN custom metadata published' for 28 fetched NARs: LanAfterFetch::on_fetched polled lookup -> produce -> nix path-info every 100 ms for up to 2 s per fetched NAR (4 slots) while Nix was still substituting, i.e. subprocesses against nix-daemon during the realise, mostly wasted. The store index's background admission already admits new paths once the store is quiet (2 s). Fix: on_fetched indexes only.

## Status (agent, ~2 h budget spent) - In Progress, no AC met
Full write-up: evidence/task-347/RESULTS.md.
* Per request the daemon adds ~0 on Nix -> daemon -> upstream (VM journal, before/ at 2545829): narinfo serve = upstream time (p50 48.5 ms); pool reuses 18/30 narinfo and 55/56 NAR sends, fresh connects cost 1 RTT (47 ms) as for Nix direct; disk cache read <= 1 ms; timed-realise narinfos all holders=0 head_start=0.
* VM quick-small-none before (load 10->20): none 102%/114% cold/warm, inside the 93-123% spread of earlier runs. iter-fix1 run INVALID (load 22).
* Robust unexplained signal: consumer daemon CPU 800-900 ms per graphviz realise (none arm) vs 50-311 ms idle (direct arm). perf refused on this host (perf_event_paranoid=2), so not attributed yet.
* Removed LanAfterFetch's nix path-info polling during a realise (874b1d1); it did not move the CPU number.
* lan-overhead cannot test keep-alive (testproxy Connection: close); 3 partial runs at load 8-11 passed narinfo (unreachable 61-63 vs direct 70-93).
* Gates on 9187f07: fmt ok, just lint 18/18, just test 1187/0, e2e lan-custom-build 37/37 + lan-custom-private-bootstrap 38/38.
Open: attribute the daemon CPU (e.g. a VM variant with perf in the guest, or tokio-console / per-thread /proc stat sampling); medians-of-3 graphviz+mpv direct+none (variants small-none, mpv-none added) and just lan-overhead x3 at load < 12 not run.

2026-12-15: cold cost isolated to the awaited disk-cache install on the narinfo response path -> TASK-389 (branch task-389, 9930570).
<!-- SECTION:NOTES:END -->
