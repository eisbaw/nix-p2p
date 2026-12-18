---
id: TASK-485
title: >-
  PERF-30 Bound post-fetch reconciliation work and coalesce concurrent
  withdrawals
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
Static review at 767f9c1. Re-confirm against current HEAD before fixing. Each correlated hit can spawn a full filesystem sweep under the announcement ledger lock and duplicate pending withdrawals. TASK-239 concerns idle nodes only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-30 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Hold a withdrawal across repeat hits, verify bounded work, retries and later cleanup, isolate filesystem work from HTTP workers.
<!-- AC:END -->
