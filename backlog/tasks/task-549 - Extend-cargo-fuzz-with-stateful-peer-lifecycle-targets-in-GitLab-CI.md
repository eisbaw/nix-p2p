---
id: TASK-549
title: Extend cargo-fuzz with stateful peer lifecycle targets in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:28:00Z'
updated_date: '2026-12-20T23:26:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Build on TASK-113 and TASK-408. Exercise sequences of relay attempts, address referrals, expiry, cancellation and reconnection beyond single-message parsing. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Register coverage-guided targets with invariant checks for dial policy, retry bounds and retained state. Include known regression seeds.
- [x] #2 Run short merge request checks and longer scheduled campaigns with a reusable sanitized corpus. Prove a seeded failure is minimized and replayable.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed missing stateful targets on 9839bd4e. The registry check rejected the missing jobs before registration. GitLab !62 merged as 10f35ab1. Pipeline 1663 passed all 122 automatic jobs including 39332 and 39333 with 161319 peer and 230420 relay cases over 120 seconds each. Pipeline 1664 jobs 39387 and 39388 passed 900 seconds each with 798751 and 1024610 executions. Job 39389 rejected the planted unknown relay, reduced the seed to 07 0d, checked both single deletions, and replayed the seed and minimized trace clean after restoring authorization. Schedule 21 verified active on master Thursdays at 05:30 UTC. Keep both MR checks blocking. These synthetic event sequences check modeled invariants, not every live network interleaving.

Integration exposed duplicate ASan builds and contention between parallel checkouts. Removed redundant builds and queued both matrices under one GitLab resource group. Pipeline 1714 passed every fuzz target and both stateful jobs 41341 and 41342. This trades parallelism for bounded job execution on the shared runner.
<!-- SECTION:NOTES:END -->
