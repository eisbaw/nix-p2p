---
id: TASK-539
title: Exercise resource cleanup with Proptest, Tokio time and cgroups in GitLab CI
status: To Do
assignee: []
created_date: '2026-12-20T06:27:00Z'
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
- [ ] #1 Generate cancellation, timeout, retry and disconnect sequences with controlled time. Check per-peer and global limits and eventual return to baseline.
- [ ] #2 Run bounded seeds on merge requests and longer scheduled stress under isolated cgroup limits. Capture peak memory, task counts and minimal failing seeds.
- [ ] #3 Show a deliberately leaked reservation fails and the restored implementation passes.
<!-- AC:END -->
