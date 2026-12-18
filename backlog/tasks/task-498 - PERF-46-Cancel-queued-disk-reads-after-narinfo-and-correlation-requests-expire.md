---
id: TASK-498
title: PERF-46 Cancel queued disk reads after narinfo and correlation requests expire
status: To Do
assignee: []
created_date: '2026-12-18T10:14:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at f39d1d4. Re-confirm against current HEAD before fixing. Discarded async requests detach queued blocking read handles. After a disk stall obsolete reads delay recovery. TASK-28 moved disk IO off workers but did not cancel queued work.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-46 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Block one worker and cancel lookups, verify queued reads do not perform IO after recovery. Keep valid lookups and intentional writes, and never turn private correlation cancellation into an upstream miss.
<!-- AC:END -->
