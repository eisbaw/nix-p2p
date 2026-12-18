---
id: TASK-526
title: PERF-59 Reduce receiver handoffs for immediately available Bao wire fragments
status: In Progress
assignee: []
created_date: '2026-12-18T21:45:00Z'
updated_date: '2026-12-18T21:49:00Z'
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
- [ ] #2 Preserve bytes, cancellation, early delivery, terminal errors and backpressure with bounded work per poll
- [ ] #3 Check GitLab workspace and VM results against the tagged baseline before accepting
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at a63f8f47. Red checkpoint 5c7dd424 measured 33 handoffs vs nine expected at 4096 bytes in the isolated receiver. Bounded batching passed four component tests and Clippy. GitLab workspace and VM comparison pending.
<!-- SECTION:NOTES:END -->
