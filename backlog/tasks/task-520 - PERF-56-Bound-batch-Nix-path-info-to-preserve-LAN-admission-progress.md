---
id: TASK-520
title: PERF-56 Bound batch Nix path-info to preserve LAN admission progress
status: In Progress
assignee: []
created_date: '2026-12-18T16:56:00Z'
updated_date: '2026-12-18T17:36:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
A stalled batch path-info query blocks startup readiness and later admissions.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Test stalled batches and enforce a total deadline including fallback while preserving retries.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 5842914. Startup alias signing and admission await an unbounded batch.

Red at 4ed4b38, GitLab job 30320. startup readiness and the second fresh chunk both timed out.
<!-- SECTION:NOTES:END -->
