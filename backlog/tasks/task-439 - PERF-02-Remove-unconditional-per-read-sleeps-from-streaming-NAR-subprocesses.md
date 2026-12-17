---
id: TASK-439
title: PERF-02 Remove unconditional per-read sleeps from streaming NAR subprocesses
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - performance
  - performance-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. proc-supervisor/src/process_group.rs reads at most 64 KiB per streaming iteration then sleeps 1 ms even with ready data. fabric-libp2p/src/nar.rs uses this for both passes. Related TASK-216.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm PERF-02 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Compare sustained throughput and idle CPU before and after with a ready producer. Verify backpressure, cancellation, stderr draining, byte limits and process cleanup.
<!-- AC:END -->
