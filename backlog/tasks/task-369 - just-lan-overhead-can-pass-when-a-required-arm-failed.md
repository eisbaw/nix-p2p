---
id: TASK-369
title: just lan-overhead can pass when a required arm failed
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-14T23:45:00Z'
labels:
  - performance
  - measurement
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #9). scripts/lan_overhead.py:596-617, 788-831, 1377-1516: points with problems (failed realise, missing LAN canary, healthy peer served nothing) are dropped by 'if not p.get("problems")'; a missing direct baseline returns empty failed; run_grid fails only on a non-empty failed list. abs(control-direct) is accepted as noise though control includes daemon overhead. The never-slower gate cannot be trusted until it fails closed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A missing or failed required point (cold or warm) is a non-passing outcome
- [ ] #2 Noise is estimated from repeated direct/direct runs under matched load
- [ ] #3 Mutation: break the LAN path -> gate RED
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Prerequisite for trusting TASK-352 AC#4 / TASK-341 AC#4 / TASK-309 AC#5: those cite just lan-overhead passing.
<!-- SECTION:NOTES:END -->
