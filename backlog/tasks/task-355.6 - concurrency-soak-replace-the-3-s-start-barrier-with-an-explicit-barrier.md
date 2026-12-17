---
id: TASK-355.6
title: 'concurrency soak: replace the 3 s start barrier with an explicit barrier'
status: Done
assignee: []
created_date: '2026-12-06T21:13:00Z'
updated_date: '2026-12-17T05:55:00Z'
labels:
  - e2e
  - tests
dependencies: []
parent_task_id: TASK-355
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. libp2p-concurrency-soak relies on a 3 s start delay to make its clients overlap.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Clients start on an explicit barrier (all ready, then go) so overlap holds regardless of load
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 0bd29cc (merge of ccf91e0). Replaced fixed 3s SOAK_BARRIER_NS sleep in scripts/e2e_harness.py with an explicit BARRIER_READY stdout / GO stdin handshake (podman run -i, BackgroundClient.await_barrier_ready / release_barrier, release_explicit_barrier). Verified by explicit_barrier_self_test in scripts/e2e_harness.py --self-test (4/4 overlap across staggered starts + early-exit non-deadlock).
<!-- SECTION:FINAL_SUMMARY:END -->
