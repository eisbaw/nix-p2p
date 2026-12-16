---
id: TASK-388
title: upstream budget test is wall-clock bound and fails under load
status: Done
assignee: []
created_date: '2026-12-15T10:08:00Z'
updated_date: '2026-12-16T12:00:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 7e6f8ff (commit 3bbb585). The budget test now pins the COMPUTED composed cap (deterministic window whose width is an enforced bound, not host speed) with a loose-budget control asserting the exact local cap; no clock injection needed. Load-proven 50/50 on one CPU pinned against 5 nice-0 spinners, budget_tests module 5/5, twice.
<!-- SECTION:FINAL_SUMMARY:END -->
