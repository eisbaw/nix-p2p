---
id: TASK-443
title: SEC-27 Bound pending and established libp2p connections
status: Done
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T03:46:00Z'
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
- [x] #1 Re-confirm SEC-27 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Flood stalled TCP upgrades, established peers and repeated connections per peer. Verify caps, outbound headroom and recovery.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec27. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Incoming, pending, established and repeated connection limits, outbound headroom and release passed.
<!-- SECTION:NOTES:END -->
