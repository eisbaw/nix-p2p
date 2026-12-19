---
id: TASK-526
title: PERF-59 Reduce receiver handoffs for immediately available Bao wire fragments
status: In Progress
assignee: []
created_date: '2026-12-18T21:45:00Z'
updated_date: '2026-12-19T10:19:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm at HEAD. Receiver pump_bao_wire hands every successful short read to the blocking verifier separately. TASK-514 concerns the sender. Test batching already available fragments without waiting or increasing the 64 KiB limit.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Reconfirm the current code and demonstrate excess handoffs with a fragmented input test before fixing
- [x] #2 Preserve bytes, cancellation, early delivery, terminal errors and backpressure with bounded work per poll
- [ ] #3 Check GitLab workspace and VM results against the tagged baseline before accepting
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a63f8f47. Red checkpoint 5c7dd424 measured 33 handoffs vs nine expected at 4096 bytes in the isolated receiver. Bounded batching passed four component tests and Clippy. GitLab workspace and VM comparison pending.

Rejected both batching variants. Eager reads in job 37224 lost to 9b73ec08 with warm 14787 vs 12459 ms and 49 vs 0 upstream NAR GETs. Red 37230 and green 37232 checked first delivery. Job 37231 ABBA with verified full publication measured 12749, 12930, 16651, 14740 ms and 0, 2, 71, 0 GETs. Preserve master production behavior, add no-read-ahead and readiness coverage. See hyp R-de9f8bd4.
<!-- SECTION:NOTES:END -->
