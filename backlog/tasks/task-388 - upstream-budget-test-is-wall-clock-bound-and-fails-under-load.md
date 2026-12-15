---
id: TASK-388
title: upstream budget test is wall-clock bound and fails under load
status: To Do
assignee: []
created_date: '2026-12-15T10:08:00Z'
labels:
  - testing
  - flaky
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
daemon-core upstream::budget_tests::inner_hop_caps_to_incoming_budget_and_forwards_remainder measured 709 ms against an expected 750-800 ms window at load ~20 (TASK-362 lane, 2026-12-15); passes alone. A test that observes the wall clock it does not own: use tokio's paused clock or an injected clock, not a wider window.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The test uses controlled time and passes 50x pinned to one busy CPU
<!-- AC:END -->
