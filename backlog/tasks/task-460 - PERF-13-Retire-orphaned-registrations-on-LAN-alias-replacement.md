---
id: TASK-460
title: PERF-13 Retire orphaned registrations on LAN alias replacement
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
Static review at 098afda. Re-confirm against current HEAD before fixing. LanAliases::admit skips eviction for a rebuilt store hash pointing to a new NAR. Old registrations consume bounded capacity after the old alias disappears.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-13 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Replace an alias at capacity one, check old key removal, equal NAR siblings, rollback and restart.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. Replacement at capacity one failed with LAN supply path budget exhausted.

Reconfirmed at HEAD 99f5d25 in GitLab 1352 job 22300. Capacity and rollback cases both hit the indexed LAN alias panic. Replacement now needs a single unlink when victim equals incoming hash.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Capacity-one replacement, rollback, restart and equal-NAR coverage passed. Postcommit cancellation tracked separately in TASK-464.
<!-- SECTION:NOTES:END -->
