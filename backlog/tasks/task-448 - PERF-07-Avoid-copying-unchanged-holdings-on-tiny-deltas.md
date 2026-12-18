---
id: TASK-448
title: PERF-07 Avoid copying unchanged holdings on tiny deltas
status: Done
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs clones every set under the peers lock for generation-only and unrelated changes.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-07 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Apply empty and NAR-only deltas to large holdings. Check store allocation stability and transactional bounds, gains and acknowledgements.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect perf07. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Small deltas preserved the unchanged store allocation. Holdings bounds and gain properties passed.
<!-- SECTION:NOTES:END -->
