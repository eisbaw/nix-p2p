---
id: TASK-506
title: SEC-76 Keep NAR dump reservations until blocking store walks finish
status: Done
assignee: []
created_date: '2026-12-18T13:01:00Z'
updated_date: '2026-12-18T13:37:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Timed out StorePath dump detaches after admission and releases capacity early. TASK-502 covers earlier catalog checks only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Retain byte and count permits through a stalled dump, cancel queued work on timeout
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a1357bc. Blocking dump can outlive both byte and count reservations.

Red at 17c3c73 in GitLab workspace tests 29026. Both reservations released before the stalled dump exited.

GitLab job 29061 at c5e48f0 passed. Active walks retained count and byte capacity. Queued work was canceled.
<!-- SECTION:NOTES:END -->
