---
id: TASK-469
title: SEC-48 Bound normalized Kademlia peer addresses before retaining records
status: Done
assignee: []
created_date: '2026-12-18T03:43:00Z'
updated_date: '2026-12-18T05:28:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2491e75. Re-confirm against current HEAD before fixing. vendor/libp2p-kad protocol.rs reserves the entire repeated address count and appends a PeerId to each empty or repeated address. A small packet can pin hundreds of KiB per provider. TASK-452 concerns the routing table only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-48 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Decode thousands of empty and repeated addresses with real endpoints. Bound normalized count, capacity and bytes and prevent oversized provider retention.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f530f15 before fixing. GitLab 1358 job 22963. Decoded 5200 addresses instead of one and oversized retained provider allocation.

GitLab pipeline 1359 passed all 114 scheduled jobs on e77163e, including cargo-test 23080. Kademlia wire and storage address limits verified.
<!-- SECTION:NOTES:END -->
