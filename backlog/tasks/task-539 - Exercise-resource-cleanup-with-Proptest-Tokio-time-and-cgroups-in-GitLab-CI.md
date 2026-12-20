---
id: TASK-539
title: Exercise resource cleanup with Proptest, Tokio time and cgroups in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:27:00Z'
updated_date: '2026-12-20T07:25:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Extend TASK-112 and TASK-410 with adversarial lifecycle sequences for streams, decoders, relay attempts and reservations. Reuse SEC-91. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Generate cancellation, timeout, retry and disconnect sequences with controlled time. Check per-peer and global limits and eventual return to baseline.
- [x] #2 Run bounded seeds on merge requests and longer scheduled stress under isolated cgroup limits. Capture peak memory, task counts and minimal failing seeds.
- [x] #3 Show a deliberately leaked reservation fails and the restored implementation passes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed missing lifecycle stress coverage against 0d299e05. MR job 37741 passed in 52s. Schedule 18 selected only job 37699, which passed in 191s with 2048 cases per property, 13172736 peak bytes and 5 peak tasks. Job 37702 exposed a shared target directory issue. After e4e40118 isolated the mutant target, job 37827 detected the leak, minimized to one step and passed all four restored checks. See docs/resource-lifecycle.md for replay.
<!-- SECTION:NOTES:END -->
