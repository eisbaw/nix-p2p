---
id: TASK-418
title: SEC-08 Reserve local Kademlia publication capacity under remote provider flood
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T04:27:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. Check fabric-libp2p/src/swarm.rs content_store_config and pinned MemoryStore shared provider keys. Remote ADD_PROVIDER inserts may exhaust the 1024 slots needed by announcer.rs start_providing. Related TASK-205.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Exercise a scoped peer filling distinct keys. Verify new local publication succeeds and remote storage stays bounded.
- [x] #3 Re-confirm SEC-08 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Fill remote values to capacity, then publish and withdraw locally. Verify same-key remote writes cannot mask the local value and both budgets remain bounded.
- [x] #5 Re-confirm SEC-08 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Fill remote slots, expire keys, accept an unrelated fresh key and preserve refreshed guards without a full scan per packet.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Remote provider keys prevented local publication. Separate stores now reserve local capacity. The aggregate permits 1024 remote keys and 1024 local keys.

SEC-08 review at 098afda. Reserve local Kademlia value slots too. ReservedStore isolates provider advertisements but stores local and remote values together. Remote PUT_VALUE can block local publishing or overwrite the local value.

Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. Remote PUT replaced a local value and the remote value flood blocked local publication with MaxRecords.

SEC-08 review at 99f5d25. Reclaim expired remote Kademlia provider slots. ReservedStore remote providers are only removed on same-key lookup. A flood of 1024 never queried keys permanently excludes fresh providers, even after expiry.

Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Unqueried expired keys caused MaxProvidedKeys for a new key.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Provider and value floods, local precedence, remote expiry and refresh churn all passed.
<!-- SECTION:NOTES:END -->
