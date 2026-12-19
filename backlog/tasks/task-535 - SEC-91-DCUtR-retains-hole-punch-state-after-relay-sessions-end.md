---
id: TASK-535
title: SEC-91 DCUtR retains hole punch state after relay sessions end
status: Done
assignee: []
created_date: '2026-12-19T16:27:00Z'
updated_date: '2026-12-19T17:04:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on current HEAD before fixing. Pinned DCUtR 0.15.0 retains direct-to-relay mappings and retry counters after failed upgrades. Repeated relay sessions could cause unbounded state.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on HEAD with failing lifecycle tests before fixing
- [x] #2 Release attempt state after failures, success and relay teardown, preserving the retry bound
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed before fixing in MR !57. Red GitLab job 37512 retained three mappings and one retry counter after exhaustion. Release per-attempt state on success, failure and relay teardown, including a late failure after teardown. Focused and namespace tests passed on c62e8cce in job 37515.
<!-- SECTION:NOTES:END -->
