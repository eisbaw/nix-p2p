---
id: TASK-538
title: Make isolated network canaries mandatory in GitLab CI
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
Re-confirm the gap on current HEAD before implementation. The referral-canaries job is manual and allows failure. Extend TASK-281 and SEC-86 through SEC-92 coverage at the actual socket boundary. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Run just referral-canaries automatically on merge requests and default branch with namespace isolation and fail on missing prerequisites.
- [ ] #2 Demonstrate a forbidden dial fails the job using a disposable mutation. Verify permitted LAN and public controls pass without external traffic.
<!-- AC:END -->
