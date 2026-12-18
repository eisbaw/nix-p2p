---
id: TASK-521
title: PERF-57 Offload blocking holdings snapshots from the inbound accept loop
status: In Progress
assignee: []
created_date: '2026-12-18T16:56:00Z'
updated_date: '2026-12-18T16:57:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Store stat or snapshot rebuild can block new inbound holdings pushes.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Test inbound progress during a stalled snapshot and bound outstanding snapshot work.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 5842914. The inbound select loop synchronously invokes a snapshot that can block in store metadata.
<!-- SECTION:NOTES:END -->
