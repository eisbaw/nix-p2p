---
id: TASK-479
title: SEC-52 Bound Kademlia value record key retention
status: Done
assignee: []
created_date: '2026-12-18T08:20:00Z'
updated_date: '2026-12-18T10:00:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 9d3a505. Re-confirm against current HEAD before fixing. ReservedStore accepts an oversized remote key with a tiny value. 4096 near-packet-sized keys retain about 60 MiB of unnecessary bytes. SEC-44 bounds skip hints only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-52 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Reject oversized keys before storage, replication or hinting. Retain the normal 32 byte provider key.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 85dc188 before fixing. Source inspection and separate regression checkpoint in pipeline 1370. Remote put forwards unchecked keys to MemoryStore. Provider keys already have a length control. CI result pending.

GitLab pipeline 1371 passed all 114 scheduled and two manual jobs on 2474725, including cargo-test 24409. Job 24291 reproduced oversized remote PUT keys. Normal keys and bounded rejection passed.
<!-- SECTION:NOTES:END -->
