---
id: TASK-361
title: The narinfo disk index is rewritten in full on every cold install
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-14T23:45:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #12). daemon-core/src/narinfo_cache.rs:652-669, 802-816, 1027-1038: every install walks book.lru, serialises the whole index and writes it while holding the bookkeeping write lock; the foreground narinfo response awaits it. With a 100 000-entry cap a cold closure pays O(entries) per narinfo and concurrent requests serialise on the lock: nix-p2p slower than direct on exactly the cold path.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A cold narinfo response does not wait for an index write proportional to the cache size
- [ ] #2 Benchmark: cold closure against an already-large cache dir (>=50k entries) shows narinfo latency within noise of an empty cache
- [ ] #3 Restart after a crash between install and index checkpoint still reconciles (no lost or phantom entries)
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Same cold-narinfo budget as TASK-309 (AC#2: LAN stage <=10 ms p50); TASK-309 did not look at the disk-cache index write.
<!-- SECTION:NOTES:END -->
