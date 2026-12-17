---
id: TASK-450
title: PERF-09 Preserve retry bounds for large invalid admission queues
status: To Do
assignee: []
created_date: '2026-12-17T23:02:00Z'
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
- [ ] #1 Re-confirm PERF-09 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Requeue over 16448 invalid names in batches through the retry limit. Require eventual drain and bounded state.
<!-- AC:END -->
