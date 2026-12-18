---
id: TASK-504
title: SEC-74 Limit candidate NAR verification output before buffering
status: In Progress
assignee: []
created_date: '2026-12-18T12:51:00Z'
updated_date: '2026-12-18T12:51:00Z'
labels:
  - security
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Verifying candidate paths collects unbounded nix-store stdout before checking the size. TASK-229 only covers estimated work for peer hold queries. SEC-73 protects the index after dumping.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Prove with a controlled overrun that the candidate ceiling is enforced while dumping, preserve exact-size verification and cleanup
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at e504a1e. CommandNarDumper uses stdout_limit None for candidate verification, including when a size ceiling is already known.
<!-- SECTION:NOTES:END -->
