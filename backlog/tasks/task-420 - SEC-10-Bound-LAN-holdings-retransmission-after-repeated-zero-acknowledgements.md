---
id: TASK-420
title: SEC-10 Bound LAN holdings retransmission after repeated zero acknowledgements
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T11:22:00Z'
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
- [x] #2 If confirmed, address the root cause. Test repeated zero acknowledgements from multiple peers. Bound aggregate bytes and retry work while allowing a restarted receiver to resynchronize.
- [x] #3 Re-confirm SEC-55 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Simulate reconnects, repeated zero acknowledgements and slow groups. Bound aggregate bytes, retained cooldown state, and time to serve healthy peers. Verify a restarted receiver resynchronizes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A peer acknowledging zero caused repeated full snapshots. The loopback regression passes with bounded concurrency and retry delay. Verify aggregate bytes and fairness under multiple peers.

SEC-55 review at d740002. Preserve holdings push cooldowns and fair scheduling across reconnects. Changing ConnectionId or dropping disconnected targets erases backoff. Two groups of four slow peers can also prevent a ninth healthy peer from being scheduled.

Reconfirmed at HEAD d9972b7 before fixing. PushSchedule retains only live targets and resets retry_after on replacement. Four slots are assigned in connection iteration order. MR !22 simulates reconnects and alternating groups.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 27234 failed both zero-ack reconnect and silent group starvation tests. Fairness and cooldown controls passed.
<!-- SECTION:NOTES:END -->
