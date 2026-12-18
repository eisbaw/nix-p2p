---
id: TASK-436
title: SEC-25 Bound outbound LAN calibration work during peer churn
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T08:56:00Z'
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
- [x] #1 Before any fix, re-confirm SEC-25 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Exercise stalled peers and reconnect churn with a controlled clock. Verify bounded concurrent probes, byte rate and scheduling work, plus fair progress for stable peers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec25. The regression failed before production changes in job 20355.

GitLab 1368 cargo-test 24095 on 9d3a505 passed. Stalled peers held two simultaneous probes. A deferred peer progressed after release. The controlled clock limited rotating identities to 64 starts per interval at 1000000 requested bytes each.
<!-- SECTION:NOTES:END -->
