---
id: TASK-413
title: SEC-03 Bound negative cache invalidation from repeated Bloom pushes
status: Done
assignee: []
created_date: '2026-12-17T13:35:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. holdings.rs gained_by_full reports unknown gain even for repeated Bloom sets. NarinfoNegativeInvalidator invokes synchronous invalidate_all_negatives in narinfo_cache.rs.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Test identical and changing pushes with refilled negatives. Bound disk work and invalidations while preserving positives and TASK-365 visibility of real gains.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Repeated identical Bloom snapshots caused repeated invalidations. The replay property and one-word Kani proof now pass. Disk sweeps are coalesced. Verify changing-filter churn with refilled negatives before closure.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Repeated and changing Bloom bursts, exact gains and refilled negatives passed the disk-cache controls.
<!-- SECTION:NOTES:END -->
