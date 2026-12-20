---
id: TASK-546
title: Use Loom in GitLab CI to test cancellation and state ownership races
status: Done
assignee: []
created_date: '2026-12-20T06:28:00Z'
updated_date: '2026-12-20T20:27:00Z'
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
- [x] #1 Run bounded interleavings on relevant merge requests and deeper checks on schedule. Record bounds and replay instructions.
- [x] #2 Demonstrate a lost cleanup or double release is detected. Check restored code for leaks, deadlock and double release within those bounds.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed missing cancellation models on b62e8853. GitLab !63 jobs 39560 and 39647 detected the missing cleanup and passed the restored permit, supervisor and single-flight models. Two threads, 500 branches, one preemption per MR execution and three in deep runs. Use nix develop -c just security-loom deep and the replay commands in security/concurrency/README.md. Adopt as bounded checks. They do not model Tokio, every queue state or arbitrary thread counts.

Merged !63 as 7a1be24c with all 125 automatic jobs passing. Verified daily master schedule 22 at 03:40 UTC.
<!-- SECTION:NOTES:END -->
