---
id: TASK-531
title: SEC-87 Bound warnings for rejected NAR streams
status: To Do
assignee: []
created_date: '2026-12-19T08:26:00Z'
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
- [ ] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [ ] #2 With tracing enabled flood both rejection paths and verify bounded log volume, accurate counters and service for unrelated clients.
<!-- AC:END -->
