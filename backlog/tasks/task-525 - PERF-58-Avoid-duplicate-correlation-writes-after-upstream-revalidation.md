---
id: TASK-525
title: PERF-58 Avoid duplicate correlation writes after upstream revalidation
status: In Progress
assignee: []
created_date: '2026-12-18T19:31:00Z'
updated_date: '2026-12-18T19:31:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
SEC-84 now requires every daemon metadata request to check upstream. An identical verified reply still stages, renames and appends the sidecar every time. TASK-8 concerns ordinary TTL caching.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Keep origin verification mandatory and publish identical correlation bytes once. Replace changed replies and repair missing entries.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 48f54e0. Every validated response queues installation even when correlation bytes are unchanged.
<!-- SECTION:NOTES:END -->
