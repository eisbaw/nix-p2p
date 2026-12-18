---
id: TASK-465
title: SEC-46 Reserve testproxy capacity for fault recovery
status: Done
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T04:28:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 99f5d25. Re-confirm against current HEAD before fixing. testproxy server admission rejects control after one held NAR plus followers saturate the worker pool. The hold cannot be cleared even after disconnect.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-46 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Saturate same-key followers and prove fault clear can complete and all workers drain without restart.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Fault clear was refused behind the held transfer.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Control traffic cleared the held flight and followers drained at the admission limit.
<!-- SECTION:NOTES:END -->
