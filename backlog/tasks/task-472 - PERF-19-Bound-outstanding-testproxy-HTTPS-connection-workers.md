---
id: TASK-472
title: PERF-19 Bound outstanding testproxy HTTPS connection workers
status: Done
assignee: []
created_date: '2026-12-18T04:31:00Z'
updated_date: '2026-12-18T07:30:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at e77163e. Re-confirm against current HEAD before fixing. connect_within times out while detached DNS and per-address dial workers can outlive their request permits. TASK-428 and TASK-465 concern inbound capacity.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-19 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Bound outstanding workers through actual exit and enforce one absolute deadline across resolution and dialing. Test stalled resolution and repeated dials.
- [x] #3 Re-confirm PERF-21 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Prove plain HTTP uses a bounded DNS and connect budget while keeping client response streaming.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 167b907 before fixing. GitLab 1360 job 23197 failed. Two 5s attempts instead of one with 3s remaining. Worker accepted a second call during blocked resolution.

PERF-21 review at acdb3e7. Apply the connection deadline to plain HTTP. The default plain HTTP testproxy path uses blocking TcpStream::connect, bypassing the worker limit and deadline for resolution and connect.

Reconfirmed at HEAD 3b0a475 before fixing. GitLab 1362 job 23431 failed. Plain HTTP hit the origin even with zero connect budget.

GitLab pipeline 1361 passed all 114 scheduled jobs on acdb3e7, including cargo-test 23314. HTTPS resolution, retry budget and slot lifetime passed. Plain HTTP follow-up PERF-21 remains active.

GitLab pipeline 1363 passed all 114 scheduled jobs on 52797e1, including cargo-test 23548. Plain HTTP and HTTPS now share the bounded worker and deadline. Zero stage and total budgets prevent a request.
<!-- SECTION:NOTES:END -->
