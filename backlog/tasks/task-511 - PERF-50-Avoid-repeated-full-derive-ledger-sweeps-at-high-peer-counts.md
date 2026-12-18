---
id: TASK-511
title: PERF-50 Avoid repeated full derive ledger sweeps at high peer counts
status: Done
assignee: []
created_date: '2026-12-18T13:36:00Z'
updated_date: '2026-12-18T14:29:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Above 1024 peers all live entries are scanned on each charge and refusal. Existing tests only verify reclamation.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Deterministically count work on live peers, repeated refusals and expiry while preserving ledger semantics
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at c5e48f0. Every admission and global refusal scans all live windows above the threshold.

Red at 11044d7 in GitLab workspace tests 29269. 140352 eviction visits on 1152 identities and 65536 on 64 refusals.

GitLab job 29304 passed at b491117. Ordered expiry passed live rotations, refusals and staggered expiry with clock skew.
<!-- SECTION:NOTES:END -->
