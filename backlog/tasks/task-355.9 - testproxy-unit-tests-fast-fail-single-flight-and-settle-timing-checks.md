---
id: TASK-355.9
title: 'testproxy unit tests: fast-fail, single-flight and settle timing checks'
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
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. The unreachable fault must fail in < 500 ms; single-flight tests use 30 s completion oracles against a ~64 s negative control; several 300 ms settle checks.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Settle checks get a sequence point instead of 300 ms
- [ ] #2 Fast-fail and single-flight bounds keep their meaning with headroom for load, or use an injected clock
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Done at 6e001d4 (merge of 1feace7). Fast-fail: zero-contact identity replaces the <500ms bound; settle windows replaced by conclusive sequence points (+ missing hits==1 assert added); completion oracle derived from the injected throttle. testproxy: 65 tests (37 unit + 28 integration) pass. The 30s stalled-reader hang guard left as-is deliberately (huge-headroom guard, not a tight claim).
<!-- SECTION:NOTES:END -->
