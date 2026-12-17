---
id: TASK-417
title: SEC-07 Preserve provider replay protection across shorter refresh and restart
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
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/floor_store.rs persists the latest assertion via peer-fabric/src/record_store.rs but may lose guard_until. Related TASK-188 and TASK-379.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Persist sequence 1 expiring at 600 then sequence 2 expiring at 60. Restart at 90 and reject replay of sequence 1. Check safe eventual eviction.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A shorter refresh allowed replay of sequence 1 after restart. A persisted guard now survives the shorter TTL.
<!-- SECTION:NOTES:END -->
