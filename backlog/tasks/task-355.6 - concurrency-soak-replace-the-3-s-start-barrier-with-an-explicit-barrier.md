---
id: TASK-355.6
title: 'concurrency soak: replace the 3 s start barrier with an explicit barrier'
status: To Do
assignee: []
created_date: '2026-12-06T21:13:00Z'
labels:
  - e2e
  - tests
dependencies: []
parent_task_id: TASK-355
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. libp2p-concurrency-soak relies on a 3 s start delay to make its clients overlap.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Clients start on an explicit barrier (all ready, then go) so overlap holds regardless of load
<!-- AC:END -->
