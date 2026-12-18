---
id: TASK-487
title: SEC-57 Bound simultaneous upstream raw decoder workers
status: In Progress
assignee: []
created_date: '2026-12-18T09:20:00Z'
updated_date: '2026-12-18T09:22:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 22e3bdb. Re-confirm against current HEAD before fixing. UpstreamRawNar::decoded dispatches blocking workers without aggregate admission. Stalled upstreams or readers can exhaust the blocking pool and multiply per-stream dictionary memory. TASK-433 and TASK-384 cover timeout and cancellation only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-57 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Exercise pending file bodies, constrained blocking capacity and cancellation, verify unrelated work runs and subsequent valid downloads recover. Preserve the existing fallback contract.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 74ee89a before fixing. decoded spawns an independent blocking worker per request without aggregate admission. MR !23 holds eight decoders in a pool of eight and checks an unrelated sentinel.
<!-- SECTION:NOTES:END -->
