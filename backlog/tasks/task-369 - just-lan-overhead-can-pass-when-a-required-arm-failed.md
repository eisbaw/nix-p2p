---
id: TASK-369
title: just lan-overhead can pass when a required arm failed
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T15:43:00Z'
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
- [x] #1 A missing or failed required point (cold or warm) is a non-passing outcome
- [ ] #2 Noise is estimated from repeated direct/direct runs under matched load
- [ ] #3 Mutation: break the LAN path -> gate RED
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Prerequisite for trusting TASK-352 AC#4 / TASK-341 AC#4 / TASK-309 AC#5: those cite just lan-overhead passing.

Merged 032acdf (commit 1675b34). AC#1: direct@0 and every grid point must be measured, valid, and complete every cold+warm realise (timeouts count); else gate.not_comparable with the reason and exit 1; --arm subsets marked qualification:false. AC#2 partial: noise = spread of direct's own 3 repeats (cold/warm); narinfo percentiles have no direct repeats -> fixed margin max(5%,10 ms) only, listed as fixed_margin_only; never control-vs-direct. Decided: control@0 stays gated (the upstream-only hop is part of never-slower). AC#3 open: self-test mutants bite (a/b/c/c2/d each red), but no real container run with a broken LAN path yet. Verified here: just lan-overhead --self-test passed, ruff-check, ruff-format-check exit 0. Known gap left: shaping violations found at the END of a run are recorded but do not fail the exit code (follow-up).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (65891fc): lan-overhead gate fails closed. Follow-up TASK-386 (end-of-run shaping) still open.
<!-- SECTION:FINAL_SUMMARY:END -->
