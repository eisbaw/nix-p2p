---
id: TASK-508
title: SEC-77 Refuse symlinked narinfo staging directory before cleanup
status: Done
assignee: []
created_date: '2026-12-18T13:01:00Z'
updated_date: '2026-12-18T13:37:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Startup orphan cleanup can remove unrelated files via a .tmp symlink. TASK-480 protects testproxy only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Sentinel survives symlink startup and real staging cleanup still works
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a1357bc. Startup cleanup follows the staging directory symlink.

Red at 17c3c73 in GitLab workspace tests 29026. The linked staging directory lost the disposable sentinel. Parent-link control passed.

GitLab job 29061 at c5e48f0 passed. Linked staging and staging collisions preserved sentinels. Genuine orphan cleanup under linked parent passed.
<!-- SECTION:NOTES:END -->
