---
id: TASK-479
title: SEC-52 Bound Kademlia value record key retention
status: To Do
assignee: []
created_date: '2026-12-18T08:20:00Z'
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
- [ ] #1 Re-confirm SEC-52 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Reject oversized keys before storage, replication or hinting. Retain the normal 32 byte provider key.
<!-- AC:END -->
