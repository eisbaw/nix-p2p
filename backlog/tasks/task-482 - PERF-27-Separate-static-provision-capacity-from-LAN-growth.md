---
id: TASK-482
title: PERF-27 Separate static provision capacity from LAN growth
status: Done
assignee: []
created_date: '2026-12-18T08:20:00Z'
updated_date: '2026-12-18T10:00:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 9d3a505. Re-confirm against current HEAD before fixing. Static store registrations consume the dynamic path cap although the alias LRU excludes them. New dynamic entries can be rejected without eviction. TASK-278 covers general additive supply.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-27 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Exercise static plus dynamic growth to capacity and replacement, re-open both files, retain static supply and respect the absolute cap.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 85dc188 before fixing. Source inspection and separate regression checkpoint in pipeline 1370. Static paths consume the same canonical limit while excluded from the dynamic LRU. CI result pending.

GitLab pipeline 1371 passed all 114 scheduled and two manual jobs on 2474725, including cargo-test 24409. Job 24291 failed mixed static growth. Canonical and dynamic budgets passed replacement, promotion and reopen.
<!-- SECTION:NOTES:END -->
