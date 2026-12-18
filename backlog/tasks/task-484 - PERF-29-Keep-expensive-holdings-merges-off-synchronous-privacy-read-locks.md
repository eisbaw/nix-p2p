---
id: TASK-484
title: PERF-29 Keep expensive holdings merges off synchronous privacy read locks
status: To Do
assignee: []
created_date: '2026-12-18T09:09:00Z'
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
- [ ] #1 Re-confirm PERF-29 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Pause a merge and verify unrelated privacy reads finish, maintain authentication, aggregate accounting, ordering and disconnect semantics.
<!-- AC:END -->
