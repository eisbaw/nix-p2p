---
id: TASK-493
title: PERF-33 Refresh all stale Bloom receivers after churn
status: Done
assignee: []
created_date: '2026-12-18T09:46:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 5edd9d3. Re-confirm against current HEAD before fixing. A full response to one peer resets the global staleness counter and every other peer can receive only deltas, retaining stale bits indefinitely. SEC-03 covers negative invalidation only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-33 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Test two stale receivers across growth and removals, unrelated full requests, delayed acknowledgements and history fallback. Keep current clients and exact encoding efficient.
- [x] #3 Re-confirm PERF-34 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Hold store constant and grow or shrink NARs. Check stale receivers, exact mode and custom-only changes.
- [x] #5 Re-confirm PERF-36 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Cover small empty to growing filters for each leg, exact mode and removals.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 6883336 before fixing. full resets cumulative churn for every peer despite reaching only one receiver. MR !28 checks delayed acknowledgements, growth, removals and exact-mode controls.

PERF-34 review at 15d13cd. Track independent store and NAR Bloom refresh thresholds. LocalHoldings len only reports store entries. A growing NAR set with a fixed store never triggers a full refresh and can saturate the original tiny filter.

Reconfirmed at HEAD a4b8d9b before fixing. LocalHoldings len measures only store size while the receiver builds separate NAR filters. MR !29 holds 1000 store paths constant while changing NAR count.

PERF-36 review at d82c9e4. Size growth thresholds for a minimum Bloom word. Starting from empty, 24 additions can reach a 64-bit filter by delta alone because the floor is 16 items despite 10 bits per item.

Reconfirmed at HEAD f2bbb36 before fixing. A minimum 64-bit filter accepts 24 additions by delta because the growth floor uses 16 entries. MR !30 exercises store and NAR independently.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27485, 27487 and 27609. Independent filters refresh small and growing sets across receiver generations and preserve exact encoding.
<!-- SECTION:NOTES:END -->
