---
id: TASK-505
title: SEC-75 Bound supervisor drain work before cancellation and reaping
status: In Progress
assignee: []
created_date: '2026-12-18T13:01:00Z'
updated_date: '2026-12-18T13:19:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Continuous stderr and retained stdout can monopolize drain_pipe before retirement. TASK-380 covers PGID ownership only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Prove finite work per poll with always-readable input and preserve retention and progress
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a1357bc. Continuous stderr can prevent the next cancellation poll.

Red at 17c3c73 in GitLab workspace tests 29026. The synthetic source monopolized a drain turn.
<!-- SECTION:NOTES:END -->
