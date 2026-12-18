---
id: TASK-472
title: PERF-19 Bound outstanding testproxy HTTPS connection workers
status: To Do
assignee: []
created_date: '2026-12-18T04:31:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at e77163e. Re-confirm against current HEAD before fixing. connect_within times out while detached DNS and per-address dial workers can outlive their request permits. TASK-428 and TASK-465 concern inbound capacity.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-19 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Bound outstanding workers through actual exit and enforce one absolute deadline across resolution and dialing. Test stalled resolution and repeated dials.
<!-- AC:END -->
