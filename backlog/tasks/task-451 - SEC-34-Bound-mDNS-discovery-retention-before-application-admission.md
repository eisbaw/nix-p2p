---
id: TASK-451
title: SEC-34 Bound mDNS discovery retention before application admission
status: To Do
assignee: []
created_date: '2026-12-17T23:32:00Z'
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
- [ ] #1 Re-confirm SEC-34 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Flood discoveries with rotating identities and ports. Bound retained addresses per peer and in total, expiry, event batches and processing per poll. Exercise refresh and expiry.
<!-- AC:END -->
