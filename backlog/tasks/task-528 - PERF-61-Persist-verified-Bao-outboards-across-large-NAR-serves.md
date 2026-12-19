---
id: TASK-528
title: PERF-61 Persist verified Bao outboards across large NAR serves
status: Done
assignee: []
created_date: '2026-12-19T01:31:00Z'
updated_date: '2026-12-19T03:11:00Z'
labels:
  - performance
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirmed at 8afac11 after LZ4. Large process serves repeat proof preparation on every request. TASK-197 introduced bounded regeneration and TASK-348 covers capacity. Neither persists proofs. Reconfirm at HEAD before fixing.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Demonstrate repeated dumps with a failing warm restart test
- [x] #2 Persist bounded outboards and retain spawn admission, leaf integrity and fallback on corrupt data
- [x] #3 Compare against LZ4 only on GitLab VM and run E2E
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Red job 37060 and green 37062. VM 37061 recorded 46 hits across 76 large serves and a peer-only largest transfer in 2558 vs 5136 ms. E2E pending.

GitLab VM 37061 passed. E2E 37063 stopped in setup on a missing Nix derivation. Retry 37064 passed all scenarios on unchanged 7b50a146. See hyp R-c46a4f72 for limits and matched measurements.
<!-- SECTION:NOTES:END -->
