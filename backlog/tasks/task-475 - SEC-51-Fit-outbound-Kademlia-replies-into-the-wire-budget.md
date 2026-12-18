---
id: TASK-475
title: SEC-51 Fit outbound Kademlia replies into the wire budget
status: To Do
assignee: []
created_date: '2026-12-18T05:31:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at acdb3e7. Re-confirm against current HEAD before fixing. Stored address sets in legitimate 20-peer replies can exceed the 16 KiB packet limit. SEC-35/48/49 only bound storage and inbound work.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-51 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Bound real encoded bytes across all three lookup methods. Preserve answers before referrals and verify decoding.
<!-- AC:END -->
