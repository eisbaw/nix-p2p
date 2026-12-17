---
id: TASK-437
title: SEC-26 Expire LAN metadata backoff entries for disconnected peers
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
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
- [ ] #1 Before any fix, re-confirm SEC-26 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Rotate failing peer IDs, advance beyond the backoff window and query a different peer. Verify bounded memory, expired-entry removal and preserved suppression of recent failures.
<!-- AC:END -->
