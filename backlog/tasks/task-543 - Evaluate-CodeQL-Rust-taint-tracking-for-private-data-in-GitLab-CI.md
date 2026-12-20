---
id: TASK-543
title: Evaluate CodeQL Rust taint tracking for private data in GitLab CI
status: To Do
assignee: []
created_date: '2026-12-20T06:27:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Compare with the Paralegal pilot using TASK-541 sources and sinks. Check license and runner compatibility before deployment. Keep source and results on approved infrastructure. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Model transformations, logging, publication and explicit sanitizers. Confirm planted leaks are reported and allowed cases pass.
- [ ] #2 If permitted, run a nonblocking GitLab pilot, retain sanitized paths and compare precision, runtime and coverage. Document any licensing or technical blocker and recommend one approach.
<!-- AC:END -->
