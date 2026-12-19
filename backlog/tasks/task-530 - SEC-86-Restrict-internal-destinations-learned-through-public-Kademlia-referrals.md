---
id: TASK-530
title: >-
  SEC-86 Restrict internal destinations learned through public Kademlia
  referrals
status: Done
assignee: []
created_date: '2026-12-19T08:26:00Z'
updated_date: '2026-12-19T13:58:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 4876d120 and GitLab master 9b73ec08. Re-confirm against current HEAD before fixing. If stale, record evidence and close. vendor/libp2p-kad/src/behaviour.rs discovered saves closer-peer multiaddrs and handle_pending_outbound_connection returns them for by-ID dials. A malicious public peer can direct blind pre-auth transport probes to internal addresses. TASK-427 and TASK-434 cover Mainline bootstrap only. TASK-281 covers LAN egress.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [x] #2 In an isolated network use a public referral to a loopback TCP canary. Require zero unsolicited internal connects while preserving trusted local bootstrap and valid public dials.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on the source tree merged at 5be0af67. Red isolated job 37324 connected to loopback. Red job 37333 exposed route loss on a filtered reply. The final canary permits LAN and public controls, blocks the public-to-loopback probe and retains earlier permitted routes. Ten signed-relay repetitions passed. GitLab job 37336 passed at ad298ad9 in !55.
<!-- SECTION:NOTES:END -->
