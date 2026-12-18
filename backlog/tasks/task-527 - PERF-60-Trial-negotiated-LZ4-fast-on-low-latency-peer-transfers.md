---
id: TASK-527
title: PERF-60 Trial negotiated LZ4 fast on low-latency peer transfers
status: In Progress
assignee: []
created_date: '2026-12-18T23:52:00Z'
labels:
  - performance
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirmed at 1430b380. Low-RTT fetches offer only raw. Test LZ4 fast acceleration 4 before Bao persistence. Keep fallback policy unchanged. TASK-269 measured codecs but does not implement this path.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Reproduce missing capability and preserve legacy negotiation
- [ ] #2 Bound per-leaf buffers, preserve authentication and reject malformed input
- [ ] #3 Compare raw and LZ4 on matched VM runs with CPU, bytes and fallback counts
<!-- AC:END -->
