---
id: TASK-545
title: Measure security regression strength with cargo-mutants in GitLab CI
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
Re-confirm the gap on current HEAD before implementation. Extend TASK-282 with automated mutation testing for dial admission, signed metadata, publication policy and resource budgets. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Run a time-bounded changed-code pilot on merge requests and a broader scheduled sample. Separate survived, caught, timed-out and unbuildable mutations.
- [ ] #2 Confirm representative removed guards are caught. Report surviving mutations and define a reviewed blocking policy for critical rules.
<!-- AC:END -->
