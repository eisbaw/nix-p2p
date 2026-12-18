---
id: TASK-512
title: SEC-80 Bound successful testproxy NAR staging and transfer lifetime
status: Done
assignee: []
created_date: '2026-12-18T13:37:00Z'
updated_date: '2026-12-18T14:29:00Z'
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
- [x] #2 Prove finite staging and lifetime on no-length fills, preserve controlled holds and cleanup on failure
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at c5e48f0. Successful no-length NAR streams lack a producer deadline and wire-byte ceiling.

Red at 11044d7 in GitLab workspace tests 29269. Close-delimited fills committed both excess bytes and a late EOF.

GitLab job 29304 passed at b491117. 1 GiB per upstream cold fill and 300 seconds excluding controlled faults. Oversized, late EOF and pause controls passed. Separate downstream issue TASK-513.
<!-- SECTION:NOTES:END -->
