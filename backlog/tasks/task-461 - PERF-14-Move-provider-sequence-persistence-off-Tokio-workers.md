---
id: TASK-461
title: PERF-14 Move provider sequence persistence off Tokio workers
status: Done
assignee: []
created_date: '2026-12-18T00:49:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 098afda. Re-confirm against current HEAD before fixing. announcer.rs publishes and withdraws with synchronous snapshot and fsync on the async executor.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-14 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Use a blocked writer and verify runtime heartbeat, serialization and save-before-publish with failure injection.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. Contended sequence writer blocked the current-thread runtime during withdrawal.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Blocked writer heartbeat and failed withdrawal persistence passed. Renewal write volume tracked separately in TASK-468.
<!-- SECTION:NOTES:END -->
