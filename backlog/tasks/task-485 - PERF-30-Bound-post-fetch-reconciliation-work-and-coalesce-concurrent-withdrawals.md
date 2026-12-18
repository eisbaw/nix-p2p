---
id: TASK-485
title: >-
  PERF-30 Bound post-fetch reconciliation work and coalesce concurrent
  withdrawals
status: Done
assignee: []
created_date: '2026-12-18T09:09:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 767f9c1. Re-confirm against current HEAD before fixing. Each correlated hit can spawn a full filesystem sweep under the announcement ledger lock and duplicate pending withdrawals. TASK-239 concerns idle nodes only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-30 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Hold a withdrawal across repeat hits, verify bounded work, retries and later cleanup, isolate filesystem work from HTTP workers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD b003e14 before fixing. reconcile probes all held paths under the ledger mutex on every dispatch and leaves missing keys eligible during asynchronous withdrawal. MR !21 overlaps 64 repeated dispatches.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 25815 showed 65 duplicate withdrawals and 128 paths in one dispatch. Batch limits, retries and single-flight checks passed.
<!-- SECTION:NOTES:END -->
