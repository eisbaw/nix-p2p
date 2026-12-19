---
id: TASK-534
title: SEC-90 DCUtR accepts private hole punch targets from a relay counterpart
status: To Do
assignee: []
created_date: '2026-12-19T16:24:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on current HEAD before fixing. DCUtR accepts private hole punch targets from a relay counterpart. Verify that untrusted addresses cannot cause pre-authentication private egress.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm against current HEAD with failing tests before implementation
- [ ] #2 Reject internal targets while retaining legitimate public discovery and explicit LAN connections
<!-- AC:END -->
