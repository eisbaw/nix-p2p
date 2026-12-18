---
id: TASK-519
title: PERF-55 Bound queued outbound stream opens and skip cancelled negotiations
status: In Progress
assignee: []
created_date: '2026-12-18T16:46:00Z'
updated_date: '2026-12-18T16:57:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Inbound burst handling in TASK-517 and PERF-54 is separate. Each cloned outbound sender grants a queue slot, and Handler processes expired requests serially.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Regression for cancelled entries before live request and bounded admission across sender clones, preserve exact connection and dial-failure behavior
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 5842914. Cloned senders bypass the intended queue bound and cancelled opens still negotiate.
<!-- SECTION:NOTES:END -->
