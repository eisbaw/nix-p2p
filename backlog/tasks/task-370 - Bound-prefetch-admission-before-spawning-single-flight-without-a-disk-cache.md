---
id: TASK-370
title: Bound prefetch admission before spawning; single-flight without a disk cache
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - performance
  - hardening
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1 P1, Astra 6.2 #11). daemon-core/src/prefetch.rs:102-223, run.rs:127-151: each reference gets a detached tokio::spawn + spawn_blocking existence check before one of 16 permits; a ~2 MiB narinfo (~60k refs) queues ~60k tasks; seen.clear() lets repeats pile on. A foreground request may wait 30 s on a prefetch, then fetch again (with --no-narinfo-cache, as nix-p2p-upstream runs, a second network fetch; the unit test expects two calls). Docs promise 'never queued without bound'.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Queued + active prefetch work has a fixed ceiling (test with wide and repeated narinfos)
- [x] #2 A foreground request waiting on a prefetch gets its result, not a second fetch; the wait is charged to its own deadline
- [x] #3 Prefetch is off when no cache can be warmed
- [x] #4 Re-confirm SEC-29 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #5 If confirmed, fix with a failing regression first. Abort blocked owners in both maps. Verify empty state and fresh coalesced requests.
- [x] #6 Re-confirm PERF-10 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #7 If confirmed, fix with a failing regression first. Block a delegated 404 with simultaneous callers. Require one origin lookup, accurate status and headers, and a new lookup after completion.
- [x] #8 Re-confirm PERF-32 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #9 If confirmed, fix with a failing regression first. Measure duplicate-heavy metadata at two sizes, retain a distinct tail, keep allocations and shared lock work proportional to unique references, and preserve task and privacy limits.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Overlaps TASK-336 AC#2 (prefetch bounded, never delays its trigger); TASK-336 is In Progress, land this as its bound.

SEC-29 review at 2a51d95. Release prefetch and raw-decision registrations on owner cancellation. daemon-core/src/prefetch.rs leaves closed watch receivers after abort, preventing coalescing.

Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec29. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

PERF-10 review at fde1e3c. Coalesce delegated foreground misses. daemon-core/src/prefetch.rs drops foreground 404 results. Concurrent waiters can all repeat deliberately uncached LAN lookups.

Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The perf10 regression failed in job 21015.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Both cancellation paths and the overlapping delegated 404 with fresh retry passed.

PERF-32 review at b598412. Deduplicate borrowed prefetch references before allocation and lock acquisition. Each foreground 200 response collects two strings and locks the shared seen set once per repeated valid reference. The root task cap only applies to unique references after this work.

Reconfirmed at HEAD 9dd3688 before fixing. references collects two strings per item before prefetch_references checks seen under a mutex for each. MR !27 measures 32 and 4096 duplicates plus a unique tail.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27363. Repeated reference allocation and lock-count checks and generated input order property passed.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed ec5df53 (commit 0826b26). Prefetch takes a permit (MAX_PREFETCH_TASKS=256 queued+active, 16 fetching) BEFORE spawning; when full the reference is skipped (not marked seen). An in-flight prefetch shares its 200/404 response with a foreground request for the same hash (wait bounded by the request's own budget, else 30 s; on error/5xx the request fetches itself). Prefetch is wrapped only when a narinfo disk cache is open (RunConfig.narinfo_cached); the raw-serve memo warm-up goes with it (a discarded prefetched narinfo would cost one extra upstream request per reference). Bite tests per the lane report; gates on the merged branch: fmt-check, clippy, cargo-test 90 suites 1258 passed 0 failed.
<!-- SECTION:FINAL_SUMMARY:END -->
