---
id: TASK-365
title: >-
  A LAN 404 is cached as a negative for an hour, hiding a path a peer publishes
  later
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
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
- [ ] #1 A negative entry does not hide a path that a LAN peer lists in its holdings
- [ ] #2 Test: miss -> provider publishes -> same hash on the same running consumer is served
<!-- AC:END -->
