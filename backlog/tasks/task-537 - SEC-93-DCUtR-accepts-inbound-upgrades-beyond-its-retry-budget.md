---
id: TASK-537
title: SEC-93 DCUtR accepts inbound upgrades beyond its retry budget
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
Re-confirm on current HEAD before fixing. DCUtR accepts inbound upgrades beyond its retry budget. Verify pinned dependency and actual dial or handler behavior.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD with failing tests before implementation
- [x] #2 Enforce the intended boundary while retaining valid connectivity
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed before fixing in MR !57. Red GitLab job 37512 still offered a DCUtR upgrade at the attempt limit. Refuse exhausted inbound upgrades, including concurrent completions, and cap outbound requests. Focused and namespace tests passed on c62e8cce in job 37515.
<!-- SECTION:NOTES:END -->
