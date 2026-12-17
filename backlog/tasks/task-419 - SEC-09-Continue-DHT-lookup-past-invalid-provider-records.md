---
id: TASK-419
title: SEC-09 Continue DHT lookup past invalid provider records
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
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/swarm.rs ends GetRecord on the first answer before directory.rs validates it. Check injected and cached junk at provider_value_key. TASK-184 covers corrupt record rejection only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Prove a valid later replica can resolve within budget after an invalid first result. Reject invalid-only responses and bound lookup work.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Cached junk hid a valid replica. The lookup now continues after malformed or wrongly bound answers. Check superseded but otherwise valid signed replicas against the local replay floor separately.
<!-- SECTION:NOTES:END -->
