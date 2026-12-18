---
id: TASK-493
title: PERF-33 Refresh all stale Bloom receivers after churn
status: To Do
assignee: []
created_date: '2026-12-18T09:46:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 5edd9d3. Re-confirm against current HEAD before fixing. A full response to one peer resets the global staleness counter and every other peer can receive only deltas, retaining stale bits indefinitely. SEC-03 covers negative invalidation only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-33 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Test two stale receivers across growth and removals, unrelated full requests, delayed acknowledgements and history fallback. Keep current clients and exact encoding efficient.
<!-- AC:END -->
