---
id: TASK-535
title: SEC-91 DCUtR retains hole punch state after relay sessions end
status: To Do
assignee: []
created_date: '2026-12-19T16:27:00Z'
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
- [ ] #1 Re-confirm on HEAD with failing lifecycle tests before fixing
- [ ] #2 Release attempt state after failures, success and relay teardown, preserving the retry bound
<!-- AC:END -->
