---
id: TASK-443
title: SEC-27 Bound pending and established libp2p connections
status: To Do
assignee: []
created_date: '2026-12-17T23:02:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. fabric-libp2p/src/swarm.rs admits handshakes before the LAN gate. TASK-303 bounds NAR streams only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-27 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Flood stalled TCP upgrades, established peers and repeated connections per peer. Verify caps, outbound headroom and recovery.
<!-- AC:END -->
