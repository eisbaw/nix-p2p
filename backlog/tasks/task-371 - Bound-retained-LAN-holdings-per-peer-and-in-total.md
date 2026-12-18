---
id: TASK-371
title: SEC-23 Bound retained LAN holdings per peer and in total
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-18T03:45:00Z'
labels:
  - security
  - lan-share
  - hardening
  - review-2026-12
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs reserves old length plus additions before deduplication but charges logical length. An overlapping 524,288-item delta could retain 8 MiB while accounting for 4 MiB. Check actual retained capacity across peers.

Original report
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1, Astra 6.2 #3, GLM 5.3 P2-3: three reviewers). fabric-libp2p/src/holdings.rs:50-57, 159-181, 424-465: MAX_HOLDINGS_MESSAGE bounds one frame and MAX_HOLDINGS_PEERS the count, but deltas merge without a resulting-size check, so one LAN peer grows its sets without limit (and 64 Sybil ids x 8 MiB full sets ~512 MiB). Merge runs under the mutex request-path lookups take. Honest senders are bounded by the 4096-path announce budget (~100 KiB); TASK-342 may raise it.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Per-peer and aggregate retained item/byte ceilings enforced before mutation (transactional delta; over-limit -> ack 0 / reset)
- [x] #2 Test: a sequence of individually valid max-size deltas leaves footprint() under the ceiling
- [x] #3 Before any fix, re-confirm SEC-23 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #4 If confirmed, fix the root cause and add regression coverage. Measure allocated capacity after repeated overlapping and cancelling deltas. Enforce per-peer and aggregate byte ceilings and verify rejected updates leave prior state intact.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reopened for SEC-23 after static review of b9383f8. Re-confirm against current HEAD before fixing. Earlier completion evidence applies to the original case.

Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec23. The regression failed before production changes in job 20355.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Repeated overlapping deltas and transactional budget rejection passed. Kani verified the duplicate merge capacity accounting rule.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at bc0fff6 (commit 6cabdfb). Receiver-side retained-holdings ceilings: per-peer 128 KiB (~4x the honest 4096-path announce budget) and aggregate per-peer x 64, enforced transactionally (apply whole or refuse; ack 0 so an honest sender re-syncs). All 5 new tests fail on the old code (one peer grew to 40k items / 320 KiB). The measurement bench keeps working via PeerHoldings::with_ceilings. docs/lan-holdings.md records the TASK-342 interaction (a higher announce budget means raising the ceiling).
<!-- SECTION:FINAL_SUMMARY:END -->
