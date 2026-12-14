---
id: TASK-355.2
title: >-
  chain-timeout-invariant: make the per-hop latency and non-multiplication
  checks load-robust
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. Asserts a median per-hop added latency < 50 ms (PER_HOP_LATENCY_BOUND_MS) and a non-multiplication ratio at a 300 ms delay. Passed in CI so far; upper-bound timing that host load can push over.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The bounds are relative to a same-run baseline (or measured from product timestamps), not absolute wall-clock milliseconds
- [ ] #2 A planted per-hop multiplication still fails
<!-- AC:END -->
