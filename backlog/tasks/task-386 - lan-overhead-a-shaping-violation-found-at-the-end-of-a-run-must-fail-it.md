---
id: TASK-386
title: 'lan-overhead: a shaping violation found at the end of a run must fail it'
status: Done
assignee: []
created_date: '2026-12-15T08:50:00Z'
updated_date: '2026-12-17T04:29:00Z'
labels:
  - performance
  - measurement
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-369: scripts/lan_overhead.py checks upstream shaping at start (aborts) and at end (only recorded). A run whose shaping broke mid-run measured a different link than claimed; a tool error is a FAIL.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 An end-of-run shaping violation makes the gate FAIL with the reason
- [ ] #2 Self-test check that bites
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 6cc0793 (merge of df0b5b1). Extended gate_vs_direct in scripts/lan_overhead.py with shaping_violations so any end-of-run shaping violation fails the gate (not_comparable['shaping']) with the explicit reason and exit code 1. Bite-proven by new assertions in run_self_test() (just script lan_overhead --self-test passes).
<!-- SECTION:FINAL_SUMMARY:END -->
