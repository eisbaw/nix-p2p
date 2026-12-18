---
id: TASK-465
title: SEC-46 Reserve testproxy capacity for fault recovery
status: To Do
assignee: []
created_date: '2026-12-18T02:46:00Z'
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
- [ ] #1 Re-confirm SEC-46 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Saturate same-key followers and prove fault clear can complete and all workers drain without restart.
<!-- AC:END -->
