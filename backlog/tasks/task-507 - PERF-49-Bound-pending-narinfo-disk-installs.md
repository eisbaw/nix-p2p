---
id: TASK-507
title: PERF-49 Bound pending narinfo disk installs
status: In Progress
assignee: []
created_date: '2026-12-18T13:01:00Z'
updated_date: '2026-12-18T13:02:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-389 removed synchronous waiting. Pending background writes can now monopolize the blocking pool.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Limit writes before enqueue, ensure bounded memory and preserve invalidation and responsiveness under stalled publication
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a1357bc. No admission cap before scheduling background installs.
<!-- SECTION:NOTES:END -->
