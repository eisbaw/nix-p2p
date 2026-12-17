---
id: TASK-436
title: SEC-25 Bound outbound LAN calibration work during peer churn
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/calibration.rs scans peers quadratically every 250 ms and launches a measurement for each due connection. Each probe requests up to 1 MB. TASK-377 limits inbound service.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm SEC-25 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Exercise stalled peers and reconnect churn with a controlled clock. Verify bounded concurrent probes, byte rate and scheduling work, plus fair progress for stable peers.
<!-- AC:END -->
