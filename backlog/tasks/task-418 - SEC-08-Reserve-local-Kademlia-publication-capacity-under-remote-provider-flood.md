---
id: TASK-418
title: SEC-08 Reserve local Kademlia publication capacity under remote provider flood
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
Static review of 6f34981. Re-confirm against current HEAD before fixing. Check fabric-libp2p/src/swarm.rs content_store_config and pinned MemoryStore shared provider keys. Remote ADD_PROVIDER inserts may exhaust the 1024 slots needed by announcer.rs start_providing. Related TASK-205.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Exercise a scoped peer filling distinct keys. Verify new local publication succeeds and remote storage stays bounded.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Remote provider keys prevented local publication. Separate stores now reserve local capacity. The aggregate permits 1024 remote keys and 1024 local keys.
<!-- SECTION:NOTES:END -->
