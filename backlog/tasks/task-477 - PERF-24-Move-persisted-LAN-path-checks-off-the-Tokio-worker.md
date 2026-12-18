---
id: TASK-477
title: PERF-24 Move persisted LAN path checks off the Tokio worker
status: Done
assignee: []
created_date: '2026-12-18T07:06:00Z'
updated_date: '2026-12-18T08:49:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 87c64c1. Re-confirm against current HEAD before fixing. sign_persisted_aliases snapshots all paths and performs up to 150000 existence checks on the executor at startup. TASK-387 covers readiness ordering.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-24 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Prove the probes run off the executor and retain initial readiness ordering.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f93ae52 before fixing. Matching sources unchanged from ca15947, GitLab 1366 job 23860 failed. The path probe ran on executor ThreadId(90).

GitLab 1368 on 9d3a505 passed 114 scheduled jobs including cargo-test 24095. The independent executor released the blocked startup path probe.
<!-- SECTION:NOTES:END -->
