---
id: TASK-475
title: SEC-51 Fit outbound Kademlia replies into the wire budget
status: In Progress
assignee: []
created_date: '2026-12-18T05:31:00Z'
updated_date: '2026-12-18T06:21:00Z'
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
- [x] #1 Re-confirm SEC-51 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Bound real encoded bytes across all three lookup methods. Preserve answers before referrals and verify decoding.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 3b0a475 before fixing. GitLab 1362 job 23431 failed. FindNode/GetValue/GetProviders payloads of 17224, 17520 and 26284 bytes all exceeded 16384.
<!-- SECTION:NOTES:END -->
