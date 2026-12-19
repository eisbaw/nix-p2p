---
id: TASK-536
title: SEC-92 AutoNAT compound IP destinations can redirect a dial to loopback
status: To Do
assignee: []
created_date: '2026-12-19T16:30:00Z'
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
- [ ] #1 Re-confirm against current HEAD with failing tests before implementation
- [ ] #2 Enforce the intended boundary while retaining valid connectivity
<!-- AC:END -->
