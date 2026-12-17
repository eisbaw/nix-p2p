---
id: TASK-442
title: PERF-06 Keep Mainline bootstrap retries fast until a connection succeeds
status: To Do
assignee: []
created_date: '2026-12-17T22:39:00Z'
labels:
  - performance
  - performance-review
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/swarm.rs acknowledges queued dials. daemon-libp2p/src/mainline_bootstrap.rs treats scheduling as success and may switch from five-second to five-minute polling while still peerless. Related TASK-284.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm PERF-06 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Use a controlled clock and a refused dial followed by a reachable peer. Verify bounded fast retries continue until actual connection or warmup exhaustion, then return to the steady cadence.
<!-- AC:END -->
