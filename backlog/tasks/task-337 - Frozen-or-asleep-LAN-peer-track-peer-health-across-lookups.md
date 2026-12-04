---
id: TASK-337
title: 'Frozen or asleep LAN peer: track peer health across lookups'
status: In Progress
assignee: []
created_date: '2026-12-04T01:52:00Z'
updated_date: '2026-12-04T08:30:00Z'
labels:
  - performance
  - lan-share
  - reliability
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Remaining lan-overhead failure: a SIGSTOPped peer keeps its TCP connection, so each narinfo's raw-serve kad lookup waits the 5 s discovery deadline (kad's 10 s request timeout never fires first) and closure realise takes ~31 s vs 0.7 s direct. A 1 s kad substream timeout on LAN nodes regressed busy healthy peers and was reverted. Needed: a peer-health signal shared by kad lookups, raw-serve decisions, NAR provider selection and LAN metadata (e.g. libp2p ping with a short LAN interval that evicts the peer from the kad routing table and the provider set until it answers again; libp2p-ping is not in Cargo.lock yet). lan-overhead 20261204T014733Z (testproxy RTT 50 ms, 20 MiB/s; closure 33 paths, j16; realise = median of 3): direct 717 ms; control 702; full peer 251 (2.9x faster); healthy peer 541 (25% faster); unreachable (SIGSTOP) 31991.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 lan-overhead unreachable arm within the gate margin of direct, or within one detection interval
- [ ] #2 full and healthy arms do not regress
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Design (owner, 2026-12-04): one PeerHealth record per peer shared by kad routing, provider selection and LAN metadata. Inputs: (1) liveness from libp2p ping on LAN-confined nodes (~1 s interval, ~500 ms timeout; down after 2 misses, up on the next answer); (2) transfer stats from real NAR fetches (EWMA TTFB and throughput, recent failures). Policy: skip down peers, order providers fastest first, treat a peer slower than the LAN head start as not worth asking. Other policies can be added on the same record.

Implemented 856ed09 + 137e53c. lan-overhead 20261204T080737Z (load ~6-11): unreachable cold realise median 750 ms (was 30 737; direct 729), warm 402 (direct 337); full 260/116, healthy 558/292, control 674/328 vs direct 729/337. Remaining: the detection window (~2-3 s after a freeze) still pays the 5 s kad deadline (narinfo phase 5.3 s, first realise 15.9 s); warm NARs still try p2p before upstream (+~65 ms). Tests 1142 pass; e2e fast 16/16.
<!-- SECTION:NOTES:END -->
