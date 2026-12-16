---
id: TASK-379
title: Fail closed when the durable anti-rollback floor cannot be read or written
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T15:03:00Z'
labels:
  - security
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #16). fabric-libp2p/src/persist.rs:151-234, floor_store.rs:81-130: malformed lines skipped, read error -> empty, write error logged only; restart can accept an older record. Nix still checks content. docs/status.md acknowledges under Record-lifecycle hardening.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Durable mode distinguishes first creation from corruption and disables resolution when the floor is unavailable
- [ ] #2 Test: disk failure + restart
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e6206cc (commit 5dd2dfd). Durable mode fail-closes: an unreadable floor file or a twice-failing persist disables admission for the session (one transient persist tolerated); in-memory floors keep the session-fresh contract; docs/status.md updated. Bite: reverting to log-only -> 2 tests fail.
<!-- SECTION:FINAL_SUMMARY:END -->
