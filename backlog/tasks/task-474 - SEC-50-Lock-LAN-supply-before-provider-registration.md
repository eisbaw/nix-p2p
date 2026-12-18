---
id: TASK-474
title: SEC-50 Lock LAN supply before provider registration
status: Done
assignee: []
created_date: '2026-12-18T05:31:00Z'
updated_date: '2026-12-18T07:30:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at acdb3e7. Re-confirm against current HEAD before fixing. build_provider_supply can change lan-custom-supply.json before acquiring the fabric state lock. A losing second startup can break the live journal. TASK-188 protects other sidecars.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-50 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Reject a second writer before any mutation. Test overlapping startup and continued operation after rejection, including lock lifetime.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 3b0a475 before fixing. GitLab 1362 job 23431 failed. Second startup mutated the journal and live removal failed on changed length.

GitLab pipeline 1363 passed all 114 scheduled jobs on 52797e1, including cargo-test 23548. Overlapping startup refused mutation and the original writer could remove and restart.
<!-- SECTION:NOTES:END -->
