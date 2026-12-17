---
id: TASK-323
title: HIGH#3 test should cover the accept-loop call site, not only the helper
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-17T04:53:00Z'
labels:
  - testing
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
fabric-libp2p/src/swarm.rs ~3313 / test ~5451 (production_serve_task_holds_permit_for_task_lifetime) catches removing the permit hold inside spawn_serve_holding_permit, but a call-site mutation in run_accept_loop (passing None, dropping the permit first) stays green. Its 8x yield_now does not prove the task parked. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (gpt+opus).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The test waits on an explicit signal from the serve future instead of yield_now
- [ ] #2 A call-site mutation in run_accept_loop reddens a test, or the doc narrows the mutation-proven claim
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at c032cc3 (merge of ea4b9bd). Added accept-loop call-site coverage for ServeGate admission so the accept-loop wiring itself (not only the helper) is pinned by tests. All workspace gates green (92 suites, 1386 passed, 7/7 Kani).
<!-- SECTION:FINAL_SUMMARY:END -->
