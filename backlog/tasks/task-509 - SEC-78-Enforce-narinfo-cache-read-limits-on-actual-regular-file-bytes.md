---
id: TASK-509
title: SEC-78 Enforce narinfo cache read limits on actual regular file bytes
status: In Progress
assignee: []
created_date: '2026-12-18T13:01:00Z'
updated_date: '2026-12-18T13:19:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
read_bounded opens symlinks or special files and relies on metadata size only. TASK-27 covers disk eviction.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Refuse special leaves and symlinks without blocking, bound bytes as read and preserve parent links
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a1357bc. read_bounded trusts metadata size and follows linked leaves.

Red at 17c3c73 in GitLab workspace tests 29026. Both linked leaves and underreported procfs length bypassed read limits.
<!-- SECTION:NOTES:END -->
