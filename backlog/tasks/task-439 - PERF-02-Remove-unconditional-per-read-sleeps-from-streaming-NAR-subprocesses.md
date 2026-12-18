---
id: TASK-439
title: PERF-02 Remove unconditional per-read sleeps from streaming NAR subprocesses
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T09:13:00Z'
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
- [x] #1 Before any fix, re-confirm PERF-02 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Compare sustained throughput and idle CPU before and after with a ready producer. Verify backpressure, cancellation, stderr draining, byte limits and process cleanup.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect ready_stream_chunks_are_forwarded_without_polling_sleeps. The regression failed before production changes in job 20355.

GitLab 1371. Job 24426, four matched samples each 6f34981 versus 2474725. Median ready throughput 55.768 to 593.442 MiB/s and idle CPU 2.284 to 2.290 percent of one core. Job 24409 passed ready chunks, backpressure, cancellation, busy stderr, overrun and cleanup tests.
<!-- SECTION:NOTES:END -->
