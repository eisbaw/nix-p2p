---
id: TASK-451
title: SEC-34 Bound mDNS discovery retention before application admission
status: Done
assignee: []
created_date: '2026-12-17T23:32:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. The pinned libp2p-mdns 0.49.0 behaviour records attacker-controlled addresses and TTLs before MdnsAdmission in fabric-libp2p/src/swarm.rs. TASK-257 and TASK-262 cover application routing.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-34 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Flood discoveries with rotating identities and ports. Bound retained addresses per peer and in total, expiry, event batches and processing per poll. Exercise refresh and expiry.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The sec34 regression failed in job 21015.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Remote TTL, bounded address retention and timed removal passed.
<!-- SECTION:NOTES:END -->
