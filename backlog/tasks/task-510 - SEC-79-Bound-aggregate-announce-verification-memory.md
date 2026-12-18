---
id: TASK-510
title: SEC-79 Bound aggregate announce verification memory
status: Done
assignee: []
created_date: '2026-12-18T13:36:00Z'
updated_date: '2026-12-18T14:29:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
SEC-74 limits each dump. Concurrent materialised announce candidates can still exceed the daemon memory limit.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Use a blocking stub to verify shared capacity survives cancellation and bounds concurrent dumps
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at c5e48f0. Each candidate independently enters spawn_blocking after materialisation.

Red at 11044d7 in GitLab workspace tests 29269. A third candidate started even though two cancelled dumps still held their buffers.

GitLab job 29304 passed at b491117. Two concurrent verification slots per hook survive cancellation.
<!-- SECTION:NOTES:END -->
