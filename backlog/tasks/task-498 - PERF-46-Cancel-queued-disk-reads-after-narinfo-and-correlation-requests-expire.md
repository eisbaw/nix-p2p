---
id: TASK-498
title: PERF-46 Cancel queued disk reads after narinfo and correlation requests expire
status: Done
assignee: []
created_date: '2026-12-18T10:14:00Z'
updated_date: '2026-12-18T11:24:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at f39d1d4. Re-confirm against current HEAD before fixing. Discarded async requests detach queued blocking read handles. After a disk stall obsolete reads delay recovery. TASK-28 moved disk IO off workers but did not cancel queued work.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-46 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Block one worker and cancel lookups, verify queued reads do not perform IO after recovery. Keep valid lookups and intentional writes, and never turn private correlation cancellation into an upstream miss.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD ed09c89 before fixing. Dropping either pending cache read drops a bare spawn_blocking handle. The new test cancels 32 requests of each kind with a held worker and counts obsolete reads after release.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27731. Queued disk reads cancel across correlation and cache requests. Healthy reads recover after blocking worker release.
<!-- SECTION:NOTES:END -->
