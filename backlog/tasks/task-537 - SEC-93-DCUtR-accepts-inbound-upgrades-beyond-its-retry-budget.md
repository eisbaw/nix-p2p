---
id: TASK-537
title: SEC-93 DCUtR accepts inbound upgrades beyond its retry budget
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
Re-confirm on current HEAD before fixing. DCUtR accepts inbound upgrades beyond its retry budget. Verify pinned dependency and actual dial or handler behavior.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm against current HEAD with failing tests before implementation
- [ ] #2 Enforce the intended boundary while retaining valid connectivity
<!-- AC:END -->
