---
id: TASK-449
title: PERF-08 Skip full signed-answer pruning when no directory scan ran
status: Done
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. daemon-libp2p/src/lan_metadata.rs prunes all answers on unchanged or throttled misses, distinct from publisher snapshots.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-08 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Count visits during repeated misses and a deletion-only rescan. Only a real change should require pruning.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect perf08. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Repeated misses skipped scans and signed-answer pruning until real changes.
<!-- SECTION:NOTES:END -->
