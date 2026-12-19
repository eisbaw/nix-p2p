---
id: TASK-531
title: SEC-87 Bound warnings for rejected NAR streams
status: Done
assignee: []
created_date: '2026-12-19T08:26:00Z'
updated_date: '2026-12-19T13:58:00Z'
labels:
  - security
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 4876d120 and GitLab master 9b73ec08. Re-confirm against current HEAD before fixing. If stale, record evidence and close. fabric-libp2p/src/swarm.rs accept loop emits synchronous warnings per LAN provenance refusal and full-ceiling rejection with WARN enabled. TASK-315 addresses only NoServeGate.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [x] #2 With tracing enabled flood both rejection paths and verify bounded log volume, accurate counters and service for unrelated clients.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on the source tree merged at 5be0af67. Red job 37245 logged 512 warnings. Both warning classes now aggregate over 30 seconds. Gate counts remain exact and another stream was served. GitLab job 37336 passed at ad298ad9 in !55.
<!-- SECTION:NOTES:END -->
