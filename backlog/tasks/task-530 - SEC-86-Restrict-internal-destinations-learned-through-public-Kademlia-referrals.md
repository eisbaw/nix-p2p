---
id: TASK-530
title: >-
  SEC-86 Restrict internal destinations learned through public Kademlia
  referrals
status: To Do
assignee: []
created_date: '2026-12-19T08:26:00Z'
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
- [ ] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [ ] #2 In an isolated network use a public referral to a loopback TCP canary. Require zero unsolicited internal connects while preserving trusted local bootstrap and valid public dials.
<!-- AC:END -->
