---
id: TASK-527
title: PERF-60 Trial negotiated LZ4 fast on low-latency peer transfers
status: Done
assignee: []
created_date: '2026-12-18T23:52:00Z'
updated_date: '2026-12-19T02:10:00Z'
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
- [x] #1 Reproduce missing capability and preserve legacy negotiation
- [x] #2 Bound per-leaf buffers, preserve authentication and reject malformed input
- [x] #3 Compare raw and LZ4 on matched VM runs with CPU, bytes and fallback counts
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
GitLab 36902 passed targeted tests. 36901 raw 20.175 s and LZ4 14.148 s. Largest peer-only exchange 143324695 vs 79244338 bytes. Full exchange byte totals incomplete for memory serves. See hyp R-86d0f00b. Repeat before promotion.

GitLab E2E 36903 passed. MR !51 merged at 86013722. Independent control in 37061 shows warm duration varies by several seconds, so the trial does not establish a fixed percentage.
<!-- SECTION:NOTES:END -->
