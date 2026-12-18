---
id: TASK-432
title: >-
  SEC-20 Ignore cancelling LAN holdings deltas during negative cache
  invalidation
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T03:45:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs apply_inner reports raw additions even when removal cancels them. In daemon-libp2p/src/main.rs PendingGains promotes over 65,536 distinct additions to a full sweep. TASK-413 covers repeated Bloom snapshots.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm SEC-20 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Send advancing exact deltas with the same 65,537 additions and removals. Check that unchanged holdings cause no invalidation or disk work, while real gains invalidate matching negatives.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec20. The regression failed before production changes in job 20355.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Cancelling deltas caused no spurious invalidation. The net-gain property also passed.
<!-- SECTION:NOTES:END -->
