---
id: TASK-528
title: PERF-61 Persist verified Bao outboards across large NAR serves
status: In Progress
assignee: []
created_date: '2026-12-19T01:31:00Z'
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
- [ ] #1 Demonstrate repeated dumps with a failing warm restart test
- [ ] #2 Persist bounded outboards and retain spawn admission, leaf integrity and fallback on corrupt data
- [ ] #3 Compare against LZ4 only on GitLab VM and run E2E
<!-- AC:END -->
