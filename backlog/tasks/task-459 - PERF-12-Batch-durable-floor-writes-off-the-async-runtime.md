---
id: TASK-459
title: PERF-12 Batch durable floor writes off the async runtime
status: Done
assignee: []
created_date: '2026-12-18T00:48:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 098afda. Re-confirm against current HEAD before fixing. directory.rs resolve holds a synchronous mutex and writes a full snapshot with fsync for every advancing provider in one fanout.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-12 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Count one durable save for eight advances and zero for replay. Verify restart and fail-closed persistence. Keep executor responsive while saving.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. 8 writes instead of 1 in an eight-provider lookup. Replay wrote zero.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. The fanout persisted one batch and no replay snapshot. Heartbeat and restart checks passed.
<!-- SECTION:NOTES:END -->
