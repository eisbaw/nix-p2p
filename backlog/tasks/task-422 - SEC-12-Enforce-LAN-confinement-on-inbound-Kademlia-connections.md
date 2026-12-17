---
id: TASK-422
title: SEC-12 Enforce LAN confinement on inbound Kademlia connections
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/lan.rs accepts inbound connections based on listener scope. Check swarm.rs with a forwarded connection preserving a public source address. NAR provenance checks may leave Kademlia exposed. Related TASK-280.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test non-LAN inbound requests cannot query or insert scoped DHT records while authorized private routed peers still work.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A public remote endpoint was accepted on a private listener. The inbound guard regression now passes.
<!-- SECTION:NOTES:END -->
