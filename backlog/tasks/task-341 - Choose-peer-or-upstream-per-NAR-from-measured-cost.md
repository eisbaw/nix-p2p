---
id: TASK-341
title: Choose peer or upstream per NAR from measured cost
status: In Progress
assignee: []
created_date: '2026-12-04T18:11:00Z'
updated_date: '2026-12-04T18:12:00Z'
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
