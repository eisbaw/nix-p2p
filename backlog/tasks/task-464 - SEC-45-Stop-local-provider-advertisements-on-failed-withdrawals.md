---
id: TASK-464
title: SEC-45 Stop local provider advertisements on failed withdrawals
status: In Progress
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T03:41:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 99f5d25. Re-confirm against current HEAD before fixing. announcer.rs only calls stop_providing after tombstone quorum. A failed LAN eviction withdrawal can advertise dead content indefinitely and fill all local slots.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-45 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Withdraw with quorum unavailable. Verify local provider removed, durable tombstone and error preserved, and a later re-admission survives.
- [x] #3 Re-confirm SEC-45 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #4 If confirmed, fix with a failing regression first. Remove the second provider after one poll and verify no stale announcement.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Failed tombstone quorum retained a permanent local advertisement.

SEC-45 review at 2dc3602. Do not reannounce withdrawn providers from a queued snapshot. AddProviderJob captures all provided records before sending periodic updates. A withdrawal between polls is ignored.

Reconfirmed at HEAD 06ef0c7 before fixing. GitLab 1355 job 22651 returned a stopped provider from the queued batch.
<!-- SECTION:NOTES:END -->
