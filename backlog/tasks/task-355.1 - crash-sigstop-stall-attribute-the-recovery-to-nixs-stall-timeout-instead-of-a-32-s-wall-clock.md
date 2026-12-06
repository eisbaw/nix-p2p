---
id: TASK-355.1
title: >-
  crash-sigstop-stall: attribute the recovery to nix's stall timeout instead of
  a 32 s wall clock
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. Asserts recovery within 32 s (4x the pinned 8 s stalled-download timeout). Locally at ~3x CPU oversubscription the old code failed 4/4 and the new 3/4; it has always passed in CI so far.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The scenario proves recovery came from nix's own stall timeout (its stderr 'Timeout was reached' on the daemon URL)
- [ ] #2 The wall clock remains only as a generous hang guard
- [ ] #3 The scenario still fails if the daemon stall blocks the build
<!-- AC:END -->
