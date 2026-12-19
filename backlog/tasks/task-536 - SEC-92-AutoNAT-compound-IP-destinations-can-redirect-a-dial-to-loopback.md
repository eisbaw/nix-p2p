---
id: TASK-536
title: SEC-92 AutoNAT compound IP destinations can redirect a dial to loopback
status: Done
assignee: []
created_date: '2026-12-19T16:30:00Z'
updated_date: '2026-12-19T17:04:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on current HEAD before fixing. AutoNAT compound IP destinations can redirect a dial to loopback. Verify pinned dependency and actual dial or handler behavior.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD with failing tests before implementation
- [x] #2 Enforce the intended boundary while retaining valid connectivity
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed before fixing in MR !57. Red GitLab job 37512 and isolated wire job 37514 reached a loopback listener. Reject embedded IP addresses before TCP can use a different destination than AutoNAT observed. Property tests cover TCP and QUIC. Focused and namespace tests passed on c62e8cce in job 37515.
<!-- SECTION:NOTES:END -->
