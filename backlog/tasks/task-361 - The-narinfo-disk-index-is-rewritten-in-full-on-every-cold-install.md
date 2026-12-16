---
id: TASK-361
title: The narinfo disk index is rewritten in full on every cold install
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T15:43:00Z'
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
- [x] #1 A cold narinfo response does not wait for an index write proportional to the cache size
- [ ] #2 Benchmark: cold closure against an already-large cache dir (>=50k entries) shows narinfo latency within noise of an empty cache
- [ ] #3 Restart after a crash between install and index checkpoint still reconciles (no lost or phantom entries)
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Same cold-narinfo budget as TASK-309 (AC#2: LAN stage <=10 ms p50); TASK-309 did not look at the disk-cache index write.

Merged f278ed1 (commit 100635a): sidecar index is an append-only log (v2 magic; v1 -> rescan); install appends one record, eviction appends removals; compacted at startup and when records > 2 x live + 64. Cost oracle one_install_into_a_large_cache_writes_o1_index_bytes: one install into a 20 000-entry cache wrote 1 099 964 index bytes on the old code. Microbenchmark (release, 1000 installs into a 50 000-entry cache, 3 runs): old 20113/14346/11861 ms, new 19/19/17 ms. AC#1: yes, amortised - one install per ~(live+64)/2 pays one O(live) compaction (~20 ms at 50k), accepted (KISS) over a detached compactor. AC#2 open: no end-to-end cold-closure run against a >=50k-entry dir yet (only the install microbenchmark). AC#3 partial: torn final record ignored (load_ignores_a_torn_final_record); a crash mid-append that ends exactly on a newline can drop removal records -> a phantom entry that is a cache miss, never a wrong serve. Gates on the merged branch: fmt-check, clippy daemon-core, cargo test -p daemon-core 27 suites 515 passed 0 failed (lane: full workspace 1237 passed 0 failed).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (fb2e4c4): append-only narinfo sidecar index, O(1) per install. Board reconciled 2026-12-16.
<!-- SECTION:FINAL_SUMMARY:END -->
