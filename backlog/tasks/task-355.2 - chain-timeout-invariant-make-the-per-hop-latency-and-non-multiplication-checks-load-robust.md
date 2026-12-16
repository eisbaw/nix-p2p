---
id: TASK-355.2
title: >-
  chain-timeout-invariant: make the per-hop latency and non-multiplication
  checks load-robust
status: Done
assignee: []
created_date: '2026-12-06T21:13:00Z'
updated_date: '2026-12-16T15:41:00Z'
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

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Done at 6e001d4 (merge of 6a551bd). Interleaved paired sampling; per-hop bound derived from the same-run single-hop baseline (the 50 ms contract stays only as an idle-host floor); gap bound derived from the injected 300 ms. The synthetic multiplied sample reddens both predicates. HONEST LIMIT: load-prove not obtained - three deliberate-load runs of the OLD code stayed green (pod loopback too isolated from host load; logs-355b-bite-old*.txt), matching the task's own note that the CI failure mode was never observed. New code green on a live scenario run (per_hop 0.09ms, gap 0.5ms vs 150ms bound).
<!-- SECTION:NOTES:END -->
