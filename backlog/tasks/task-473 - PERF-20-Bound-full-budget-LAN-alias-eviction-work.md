---
id: TASK-473
title: PERF-20 Bound full-budget LAN alias eviction work
status: Done
assignee: []
created_date: '2026-12-18T05:31:00Z'
updated_date: '2026-12-18T07:30:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at acdb3e7. Re-confirm against current HEAD before fixing. At capacity a new path scans the entire map under the shared lock for the oldest alias. Equal-NAR group removal scans all siblings. TASK-471 covers disk amplification, TASK-455 unchanged renewal and TASK-460 orphan handling.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-20 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Measure admissions at capacity for distinct and shared NARs. Avoid scans per replacement, preserve LRU touch and rollback behavior, verify restart.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 3b0a475 before fixing. GitLab 1362 job 23431 failed. 24 evictions visited 576 distinct or 1128 shared aliases.

GitLab pipeline 1363 passed all 114 scheduled jobs on 52797e1, including cargo-test 23548. At capacity the distinct and shared NAR replacement cases met the visit budget and restart checks.
<!-- SECTION:NOTES:END -->
