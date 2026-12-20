---
id: TASK-547
title: Evaluate cap-std for filesystem confinement with GitLab regression tests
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
Re-confirm the gap on current HEAD before implementation. Review staging, cleanup and cache reads against SEC-37, SEC-53 and SEC-77. Pilot a directory capability on one real path and compare existing protections. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Exercise traversal, nested symlinks and concurrent path replacement in disposable test roots. Verify a sentinel outside the root is never read, changed or removed.
- [x] #2 Run the tests on GitLab for relevant changes and record compatibility, overhead and a decision on extending the pilot.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on b62e8853. A plain capability open followed the final symlink in the red test. Explicit no-follow and nonblocking options passed all three Linux tests in GitLab !63 job 39558, including FIFO, traversal, nested links, sentinel monitoring under concurrent replacement and root rotation. Single release sample over 5000 warm reads per arm measured 11638 ns/read current and 9660 ns/read candidate. Order, caches and host load limit inference. Keep isolated because pinning changes root rotation semantics. No hard link or mount protection claim.

Merged the isolated checks in !63 as 7a1be24c after all 125 automatic jobs passed. The production opener remains unchanged.
<!-- SECTION:NOTES:END -->
