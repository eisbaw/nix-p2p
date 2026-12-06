---
id: TASK-355.8
title: 'substituter-errors: client nix.conf connect-timeout = 1'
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. The scenario's client config sets connect-timeout = 1 s; a slow connect under load reads as an unreachable substituter.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The arms that need a fast refusal keep it with a stated reason; the others use a generous connect timeout
- [ ] #2 Each arm still distinguishes the failure it tests
<!-- AC:END -->
