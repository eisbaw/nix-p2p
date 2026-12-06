---
id: TASK-355.3
title: >-
  libp2p scenarios: poll an observable convergence condition instead of fixed
  kad settle sleeps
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. LIBP2P_CONVERGE_S 12, NETNS 16 and MDNS 22 are fixed sleeps before asserting; too short under load, wasted time when idle.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Each settle waits for an observable condition (e.g. provider record visible to the consumer) with a generous hang guard
- [ ] #2 No fixed settle sleeps remain in those scenarios
<!-- AC:END -->
