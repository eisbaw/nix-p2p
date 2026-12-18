---
id: TASK-484
title: PERF-29 Keep expensive holdings merges off synchronous privacy read locks
status: Done
assignee: []
created_date: '2026-12-18T09:09:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 767f9c1. Re-confirm against current HEAD before fixing. A remote delta can cause set construction and sorting under the shared read mutex. Unrelated HTTP lookups wait even when merge runs on a blocking worker. Distinct from TASK-448 copying.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-29 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Pause a merge and verify unrelated privacy reads finish, maintain authentication, aggregate accounting, ordering and disconnect semantics.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD b003e14 before fixing. apply_inner retains the peers mutex through all three merged calls while privacy checks wait on it. MR !21 pauses one such update.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 25815 reproduced unrelated privacy reads stalled during an unsigned delta merge. Staged merge and recheck controls passed.
<!-- SECTION:NOTES:END -->
