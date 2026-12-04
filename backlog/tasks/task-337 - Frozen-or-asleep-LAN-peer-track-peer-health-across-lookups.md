---
id: TASK-337
title: 'Frozen or asleep LAN peer: track peer health across lookups'
status: To Do
assignee: []
created_date: '2026-12-04T01:52:00Z'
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
