---
id: TASK-441
title: PERF-05 Filter unusable Mainline addresses before applying the discovery quota
status: Done
assignee: []
created_date: '2026-12-17T22:39:00Z'
updated_date: '2026-12-18T03:45:00Z'
labels:
  - performance
  - performance-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. mainline-rendezvous/src/lib.rs discover counts and truncates before daemon-libp2p/src/mainline_bootstrap.rs filters addresses. Invalid results can crowd out usable peers. Related TASK-427 and SEC-22.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm PERF-05 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Feed 64 unusable addresses followed by a usable peer in the same and separate batches. Find the usable peer while retaining bounded lookup time, memory and dial count.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect perf05. The regression failed before production changes in job 20355.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Unusable addresses no longer consume the discovery quota.
<!-- SECTION:NOTES:END -->
