---
id: TASK-494
title: PERF-35 Share immutable seed payloads and bound reads before allocation
status: Done
assignee: []
created_date: '2026-12-18T09:51:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 15d13cd. Re-confirm against current HEAD before fixing. The daemon reads all configured seed files before checking size and deep copies them for the supplier, authorization and periodic renewal. TASK-191 concerned a separate store-backed supplier.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-35 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Test bounded oversized file reads and a single retained payload allocation across serving, authorization and renewal. Keep public verification and mismatched digest rejection.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD a4b8d9b before fixing. Seed files are fully read before size checks and cloned separately for supply and authorization. MR !29 measures rchar on oversized input and pointer identity across consumers.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27487. Oversized reads are bounded and seed buffers are shared between the supplier and renewal paths.
<!-- SECTION:NOTES:END -->
