---
id: TASK-365
title: >-
  A LAN 404 is cached as a negative for an hour, hiding a path a peer publishes
  later
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T11:13:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #10). daemon-libp2p/src/main.rs:2444-2491, daemon-core/src/narinfo_cache.rs:123-125, 954-986: the disk cache wraps the combined LAN+upstream source and stores any 404 for 3600 s; a hit returns before holdings are consulted. Ask just before a custom build finishes on a peer -> 404 for an hour on that consumer.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A negative entry does not hide a path that a LAN peer lists in its holdings
- [x] #2 Test: miss -> provider publishes -> same hash on the same running consumer is served
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 97ed548 (commit 68139db). A holdings gain (a delta's adds, or an exact full set's diff; Bloom full sets -> invalidate all LAN-relevant negatives) fires a StoreGainObserver on PeerHoldings (fired after the peers lock; fabric gains no daemon-core dep). The daemon maps gained store fingerprints to hashes and calls NarinfoDiskCache::invalidate_negatives (the sidecar gained a status column, magic v2->v3, old logs take the designed rescan path). Bite: with drop_negatives no-op'd, 3 daemon-core tests + the daemon-libp2p e2e test fail (the second fetch stays a cached 404); the e2e covers the AC exactly: miss -> holdings push naming the hash -> same hash on the same running consumer served (source-consult count), while a not-gained hash keeps its negative. Gates on the merged branch: 90 suites, 1293 passed.
<!-- SECTION:FINAL_SUMMARY:END -->
