---
id: TASK-521
title: PERF-57 Offload blocking holdings snapshots from the inbound accept loop
status: Done
assignee: []
created_date: '2026-12-18T16:56:00Z'
updated_date: '2026-12-18T17:45:00Z'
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
- [x] #2 Test inbound progress during a stalled snapshot and bound outstanding snapshot work.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 5842914. The inbound select loop synchronously invokes a snapshot that can block in store metadata.

Red at 4ed4b38, GitLab job 30320. the watchdog expired before the inbound acknowledgement.

GitLab 30563 on a6cbaf7. The inbound acknowledgement and single-worker limit passed.
<!-- SECTION:NOTES:END -->
