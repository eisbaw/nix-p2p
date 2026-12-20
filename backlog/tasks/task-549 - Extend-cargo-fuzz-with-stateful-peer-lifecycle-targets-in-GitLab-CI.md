---
id: TASK-549
title: Extend cargo-fuzz with stateful peer lifecycle targets in GitLab CI
status: To Do
assignee: []
created_date: '2026-12-20T06:28:00Z'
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
- [ ] #1 Register coverage-guided targets with invariant checks for dial policy, retry bounds and retained state. Include known regression seeds.
- [ ] #2 Run short merge request checks and longer scheduled campaigns with a reusable sanitized corpus. Prove a seeded failure is minimized and replayable.
<!-- AC:END -->
