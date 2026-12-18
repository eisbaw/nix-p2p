---
id: TASK-452
title: SEC-35 Cap retained Kademlia addresses across Identify and mDNS updates
status: Done
assignee: []
created_date: '2026-12-17T23:33:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. fabric-libp2p/src/swarm.rs feeds repeated addresses to kad.add_address. A single identity can grow its address list and repeated update work across events. TASK-295 covers scope filtering.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-35 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Feed repeated address changes for one identity through the production admission path. Bound real kbucket addresses and event work, preserve useful routing and mixed-source updates.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The sec35 regression failed in job 21015.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Repeated peer address changes stayed bounded in the Kademlia routing table. Separate wire and retention issue tracked in TASK-469.
<!-- SECTION:NOTES:END -->
