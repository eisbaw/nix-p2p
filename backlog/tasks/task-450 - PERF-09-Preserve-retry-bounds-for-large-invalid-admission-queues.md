---
id: TASK-450
title: PERF-09 Preserve retry bounds for large invalid admission queues
status: Done
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T08:49:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. daemon-libp2p/src/lan_metadata.rs clears all retry counts past 16384 entries, permitting endless retry cycles.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-09 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Requeue over 16448 invalid names in batches through the retry limit. Require eventual drain and bounded state.
- [x] #3 Re-confirm PERF-22 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Exercise repeated replacements and more unique entries than capacity. Bound fresh and retry admission without resetting retry counts and serialize drain work.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect perf09. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. An oversized invalid admission queue exhausted retries and drained.

PERF-22 review at 87c64c1. Bound and deduplicate fresh LAN admission work. Rescans enqueue all new paths before applying the existing retry cap. Repeated changes during the quiet period accumulate duplicates and drained batches may overlap.

Reconfirmed at HEAD f93ae52 before fixing. Matching sources unchanged from ca15947, GitLab 1366 job 23860 failed. 1024 replaced paths left 17408 pending, oversized rescan 33856.

GitLab 1368 on 9d3a505 passed 114 scheduled jobs including cargo-test 24095. Fresh requeues, paused quiet time, retry exhaustion and deduplication at the batch cap passed.
<!-- SECTION:NOTES:END -->
