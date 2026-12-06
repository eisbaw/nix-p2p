---
id: TASK-355.7
title: 'crash-kill-during-narinfo: the 3000 ms narinfo latency is the kill window'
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. The kill must land inside a 3000 ms injected narinfo latency; under load it can land outside it.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The narinfo request is held by the testproxy until the kill (like hold_nar_at_bytes) instead of a timed latency
<!-- AC:END -->
