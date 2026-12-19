---
id: TASK-534
title: SEC-90 DCUtR accepts private hole punch targets from a relay counterpart
status: Done
assignee: []
created_date: '2026-12-19T16:24:00Z'
updated_date: '2026-12-19T17:04:00Z'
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
- [x] #1 Re-confirm against current HEAD with failing tests before implementation
- [x] #2 Reject internal targets while retaining legitimate public discovery and explicit LAN connections
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed before fixing in MR !57. Red GitLab job 37431 reached a TCP loopback canary through a real relay. Both DCUtR roles now reject forbidden addresses before direct dials and retain the relay. Focused and namespace tests passed on c62e8cce in job 37515.
<!-- SECTION:NOTES:END -->
