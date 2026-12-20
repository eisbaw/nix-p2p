---
id: TASK-546
title: Use Loom in GitLab CI to test cancellation and state ownership races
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
Re-confirm the gap on current HEAD before implementation. Model small shared-state components for permit release, concurrent shutdown and single-flight owner cancellation. Document which production synchronization is modeled. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Run bounded interleavings on relevant merge requests and deeper checks on schedule. Record bounds and replay instructions.
- [ ] #2 Demonstrate a lost cleanup or double release is detected. Check restored code for leaks, deadlock and double release within those bounds.
<!-- AC:END -->
