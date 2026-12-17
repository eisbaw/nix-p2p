---
id: TASK-420
title: SEC-10 Bound LAN holdings retransmission after repeated zero acknowledgements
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
Static review of 6f34981. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs message_for may regenerate and resend full snapshots every 200 ms when a peer repeatedly acknowledges zero. This concerns outbound work, distinct from TASK-371 and TASK-413.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test repeated zero acknowledgements from multiple peers. Bound aggregate bytes and retry work while allowing a restarted receiver to resynchronize.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A peer acknowledging zero caused repeated full snapshots. The loopback regression passes with bounded concurrency and retry delay. Verify aggregate bytes and fairness under multiple peers.
<!-- SECTION:NOTES:END -->
