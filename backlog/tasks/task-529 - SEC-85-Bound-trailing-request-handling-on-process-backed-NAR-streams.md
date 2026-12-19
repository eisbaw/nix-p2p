---
id: TASK-529
title: SEC-85 Bound trailing request handling on process-backed NAR streams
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
Static review of 4876d120 and GitLab master 9b73ec08. Re-confirm against current HEAD before fixing. If stale, record evidence and close. fabric-libp2p/src/nar.rs consumer_hung_up repeatedly drains a single byte after the complete request while competing with the exchange timeout. An admitted peer that keeps the read half ready can consume worker time and delay cancellation. TASK-157 covers response limits.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [ ] #2 Use an always-ready counted tail. Reject after the first unexpected byte and reap the producer, preserving normal FIN and cancellation races.
<!-- AC:END -->
