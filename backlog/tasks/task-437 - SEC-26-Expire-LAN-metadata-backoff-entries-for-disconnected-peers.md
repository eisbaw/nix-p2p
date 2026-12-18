---
id: TASK-437
title: SEC-26 Expire LAN metadata backoff entries for disconnected peers
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T03:45:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/metadata.rs records failures in swarm.rs metadata_backoff. Expired entries appear to be removed only when the same identity returns or succeeds.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm SEC-26 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Rotate failing peer IDs, advance beyond the backoff window and query a different peer. Verify bounded memory, expired-entry removal and preserved suppression of recent failures.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec26. The regression failed before production changes in job 20355.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Metadata backoff retained recent suppression and pruned disconnected identities under churn.
<!-- SECTION:NOTES:END -->
