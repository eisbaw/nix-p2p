---
id: TASK-538
title: Make isolated network canaries mandatory in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:27:00Z'
updated_date: '2026-12-20T07:15:00Z'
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
- [x] #1 Run just referral-canaries automatically on merge requests and default branch with namespace isolation and fail on missing prerequisites.
- [x] #2 Demonstrate a forbidden dial fails the job using a disposable mutation. Verify permitted LAN and public controls pass without external traffic.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed the manual rule on 0d299e05. MR !58 enables blocking runs on merge requests and the default branch. Disposable job 37691 removed the embedded IP veto and caught AutoNAT reaching the isolated loopback socket. Restored job 37740 passed all nine sentinels in 139s including allowed public and LAN controls. See artifacts/referral-canaries.txt for the sanitized summary.
<!-- SECTION:NOTES:END -->
