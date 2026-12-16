---
id: TASK-381
title: 'Metrics: hit_upstream counts 404/503 and redirects as served'
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T14:43:00Z'
labels:
  - observability
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #20). daemon-core/src/discovery.rs:1314-1331, observ.rs:134-139: served.is_ok() includes received errors and 302s.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Separate counters for upstream attempts, redirects, 2xx heads and completed transfers
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e542132 (commit 72f998d). hit_upstream counts only a 2xx head; new bounded family nix_p2p_upstream_total{phase=attempt|redirect|transfer} with a body-wrapper completion rule. Bite: a_received_404_is_an_attempt_not_a_hit fails on old code.
<!-- SECTION:FINAL_SUMMARY:END -->
