---
id: TASK-341
title: Choose peer or upstream per NAR from measured cost
status: In Progress
assignee: []
created_date: '2026-12-04T18:11:00Z'
updated_date: '2026-12-04T21:14:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-335 (evidence/task-335): once a peer is known to hold a NAR, the daemon commits to it even when it is slower. VM tournament: peer-holds-everything is 157%/178% of direct at 20 ms LAN RTT and 306%/338% at 100 ms (graphviz); mpv full warm 85% vs 54% baseline because peer bytes are RAW NARs (2.5-3.3x the compressed size) over a peer path that does ~13-22 MB/s on a 29-36 MB/s VM LAN, against 8.5 MB/s upstream for the compressed file (e.g. 143 MB raw 10.9 s from the peer vs 56.6 MB xz 6.9 s from upstream). The owner's hosts use WireGuard at 17-100 ms RTT, so this is the deployed case. Also the lan-overhead gate (4108e02, noise floor from control) still fails on narinfo by +17-28 ms on full/healthy/unreachable: consistent with the 20 ms minimum LAN head start (max(20 ms, 4 srtt)); decide when the head start is worth it (e.g. zero when no live peer can win). Decide per NAR: estimated peer cost (per-transfer round trips x RTT + raw NAR size / measured peer throughput, from peer_fabric::transfer_stats) vs upstream cost (TTFB + compressed FileSize / measured upstream throughput). The compressed size is in upstream's narinfo but not in the LAN-signed one; find a way (e.g. remember FileSize from upstream narinfos, or carry it unsigned as a hint). Keep it small; no new protocol unless needed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Peer is used only when predicted faster than upstream for that NAR; the prediction uses measured RTT/TTFB, throughput and wire bytes for both sources
- [ ] #2 VM tournament graphviz at 20 ms and 100 ms LAN: no arm slower than direct beyond noise; 1 ms LAN keeps the peer win (full <= 60% warm)
- [ ] #3 mpv full warm no worse than the TASK-335 baseline (54%)
- [ ] #4 just lan-overhead gate passes, including narinfo p50 on full/healthy/unreachable
- [ ] #5 Unit tests for the decision (slow peer, fast peer, no measurements yet, compressed vs raw size)
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
## Progress (agent)
Decision rule: peer_fabric::transfer_stats::peer_is_faster (pure), used by PeerFabricRawServe::will_serve_raw_sized (upstream narinfo path, FileSize known) and LanNarinfoSource (LAN answer kept only if a holder is predicted faster or it is not upstream-signed; else upstream narinfo preferred). Commits e352be9 (code+tests), docs (docs/lan-holdings.md 'Peer or upstream per NAR').
lan-overhead narinfo finding: on master run 20261204T175844Z (orchestrator) the narinfo phase had holders=0 head_start_ms=0 on all 16 requests in full/healthy/unreachable (NARINFO-RACE), yet p50 +17-28 ms: the excess is NOT the LAN head start. Race elapsed itself was 64-87 ms vs direct 67 client-side. To be measured at host load < 12.
Measurement policy: VM/podman runs only at 1-min load < 12 (evidence/task-341/run-tournaments.sh gates on it). before/INVALID-load-52-* was taken at load 18->52 and is not used.

## Owner decision 2026-12-04 (via orchestrator) and implementation
Owner replaced the first rule (e352be9, latency-only while bandwidth unknown): public path -> upstream only when every holder is KNOWN slower from MEASURED bandwidth; custom path always LAN (never ask upstream first), optional --lan-min-peer-bandwidth (404, Nix builds); calibration 1 MB PRNG per LAN peer after connect + every 60 s; holdings carry a custom bit (protocol v2).
Implemented a03a3bd: holdings /lan-holdings/2 custom set; fabric-libp2p/src/calibration.rs (/lan-bandwidth/1); transfer_stats::peer_known_slower (+ _any_size, calibration window, upstream-link persistence helpers); LanNarinfoSource verdict Use/PreferUpstream/Refuse + head start skipped when all holders public and known slower at every size; PeerFabricRawServe uses !peer_known_slower; <state>/upstream-link seeds upstream stats at startup. Docs ba9d7a6, PRD 9107971.
Gates on a03a3bd (private CARGO_TARGET_DIR ~/.cache/nix-p2p-target-task341): fmt ok, clippy -D warnings ok, cargo test --workspace 1181 passed 0 failed, check-no-floats ok. (Earlier runs in the shared target dir are void.)
Interim e352be9 runs moved to evidence/task-341/interim-e352be9/ (taken at load 20-46, not used). Valid master baseline: before/20261204T203059Z small-wg (load 9.2->10.7): full 100%/95%, half 127%/105% (TASK-335's 157/178% was at load 25).
<!-- SECTION:NOTES:END -->
