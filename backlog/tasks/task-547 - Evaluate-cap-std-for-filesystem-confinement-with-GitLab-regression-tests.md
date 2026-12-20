---
id: TASK-547
title: Evaluate cap-std for filesystem confinement with GitLab regression tests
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
Re-confirm the gap on current HEAD before implementation. Review staging, cleanup and cache reads against SEC-37, SEC-53 and SEC-77. Pilot a directory capability on one real path and compare existing protections. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Exercise traversal, nested symlinks and concurrent path replacement in disposable test roots. Verify a sentinel outside the root is never read, changed or removed.
- [ ] #2 Run the tests on GitLab for relevant changes and record compatibility, overhead and a decision on extending the pilot.
<!-- AC:END -->
