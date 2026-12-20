---
id: TASK-550
title: Gate GitLab releases on cargo-deny security advisories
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
Re-confirm the gap on current HEAD before implementation. TASK-234 introduced just audit. The standard job currently allows failure. Keep unrelated merge request feedback fast and define explicit release behavior. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Run a mandatory release audit and a scheduled check on the default branch. Distinguish stale or unavailable advisory data from a clean result.
- [ ] #2 Demonstrate a failing advisory fixture blocks release. Document time-limited reviewed exceptions, expiry checks and how to reproduce results.
<!-- AC:END -->
