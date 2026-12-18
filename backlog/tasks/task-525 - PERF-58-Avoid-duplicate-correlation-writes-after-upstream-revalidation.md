---
id: TASK-525
title: PERF-58 Avoid duplicate correlation writes after upstream revalidation
status: Done
assignee: []
created_date: '2026-12-18T19:31:00Z'
updated_date: '2026-12-18T21:06:00Z'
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
- [x] #2 Keep origin verification mandatory and publish identical correlation bytes once. Replace changed replies and repair missing entries.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 48f54e0. Every validated response queues installation even when correlation bytes are unchanged.

GitLab 31447 at 7c7393f reproduced unexpected second publication after an identical upstream decision.

GitLab 31646 on f2ad5fa passed the duplicate, changed and missing correlation cases with mandatory revalidation. Pipeline 1432 passed all 121 jobs after three same-SHA retries. VM 31729 full warm median 19350 ms vs 23140 direct and 18358 before the authority policy.
<!-- SECTION:NOTES:END -->
