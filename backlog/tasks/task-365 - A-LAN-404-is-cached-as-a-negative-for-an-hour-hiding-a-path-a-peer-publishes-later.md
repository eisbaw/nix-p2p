---
id: TASK-365
title: PERF-04 Prevent stale background 404 writes after LAN cache invalidation
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-18T05:29:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
  - performance-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. daemon-core/src/narinfo_cache.rs install_in_background can write an old 404 after drop_negatives removes pending state. Same-second writes also share fetched_at. This can hide a newly published path for an hour. Related TASK-389.

Original report
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #10). daemon-libp2p/src/main.rs:2444-2491, daemon-core/src/narinfo_cache.rs:123-125, 954-986: the disk cache wraps the combined LAN+upstream source and stores any 404 for 3600 s; a hit returns before holdings are consulted. Ask just before a custom build finishes on a peer -> 404 for an hour on that consumer.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A negative entry does not hide a path that a LAN peer lists in its holdings
- [x] #2 Test: miss -> provider publishes -> same hash on the same running consumer is served
- [x] #3 Before any fix, re-confirm PERF-04 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #4 If confirmed, fix the root cause and add regression coverage. Pause the writer before installation, invalidate the negative on a holdings gain, install a fresh positive in the same second and release the old writer. Verify no stale 404 on repeat lookup or restart.
- [x] #5 Re-confirm PERF-04 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Block an old 404 during fetch, invalidate, release and settle. Next lookup must fetch again.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reopened for PERF-04 after static review of b9383f8. Re-confirm against current HEAD before fixing. Earlier completion evidence applies to the original case.

Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect queued_negative_cannot_return_after_a_holdings_gain. The regression failed before production changes in job 20355.

PERF-04 review at 2a51d95. Prevent stale 404 installation across an in-flight lookup. daemon-core/src/narinfo_cache.rs invalidation during inner.fetch_within precedes queued writes.

Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect perf04. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab 1359 passed all scheduled jobs at e77163e. Job 23080 passed the running consumer holdings gain test, queued negative restart and in-flight negative settlement regressions.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 97ed548 (commit 68139db). A holdings gain (a delta's adds, or an exact full set's diff; Bloom full sets -> invalidate all LAN-relevant negatives) fires a StoreGainObserver on PeerHoldings (fired after the peers lock; fabric gains no daemon-core dep). The daemon maps gained store fingerprints to hashes and calls NarinfoDiskCache::invalidate_negatives (the sidecar gained a status column, magic v2->v3, old logs take the designed rescan path). Bite: with drop_negatives no-op'd, 3 daemon-core tests + the daemon-libp2p e2e test fail (the second fetch stays a cached 404); the e2e covers the AC exactly: miss -> holdings push naming the hash -> same hash on the same running consumer served (source-consult count), while a not-gained hash keeps its negative. Gates on the merged branch: 90 suites, 1293 passed.
<!-- SECTION:FINAL_SUMMARY:END -->
