---
id: TASK-550
title: Gate GitLab releases on cargo-deny security advisories
status: Done
assignee: []
created_date: '2026-12-20T06:28:00Z'
updated_date: '2026-12-20T09:36:00Z'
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
- [x] #1 Run a mandatory release audit and a scheduled check on the default branch. Distinguish stale or unavailable advisory data from a clean result.
- [x] #2 Demonstrate a failing advisory fixture blocks release. Document time-limited reviewed exceptions, expiry checks and how to reproduce results.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Confirmed missing tag and blocking release jobs on 023e590c with the failing CI guard. MR !59 job 38134 rejected the RustSec example RUSTSEC-2019-0024 and passed the locked workspace against c5d0516f42507460e57f18636b3dccc07e4344cb in 77s. Merged master pipeline 1627 passed all 119 automated jobs. Active daily schedule 19 on master ran only release-audit in pipeline 1628, job 38674 passed in 29s. Publication requires a successful tag job as documented in docs/development.md. No tag was created.
<!-- SECTION:NOTES:END -->
