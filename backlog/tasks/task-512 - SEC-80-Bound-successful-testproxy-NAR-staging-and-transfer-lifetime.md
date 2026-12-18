---
id: TASK-512
title: SEC-80 Bound successful testproxy NAR staging and transfer lifetime
status: In Progress
assignee: []
created_date: '2026-12-18T13:37:00Z'
updated_date: '2026-12-18T13:42:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Fixture only. TASK-446 covers buffered errors and TASK-453 covers framing. Successful close-delimited NAR fills can consume unlimited disk or time.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Prove finite staging and lifetime on no-length fills, preserve controlled holds and cleanup on failure
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at c5e48f0. Successful no-length NAR streams lack a producer deadline and wire-byte ceiling.
<!-- SECTION:NOTES:END -->
