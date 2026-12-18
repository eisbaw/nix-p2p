---
id: TASK-464
title: SEC-45 Stop local provider advertisements on failed withdrawals
status: Done
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T05:28:00Z'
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
- [x] #2 If confirmed, fix with a failing regression first. Withdraw with quorum unavailable. Verify local provider removed, durable tombstone and error preserved, and a later re-admission survives.
- [x] #3 Re-confirm SEC-45 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Remove the second provider after one poll and verify no stale announcement.
- [x] #5 Re-confirm SEC-45 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Cancel the waiter after commit starts. Require eviction cleanup and serialized retirement, even if post-commit verification fails.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Failed tombstone quorum retained a permanent local advertisement.

SEC-45 review at 2dc3602. Do not reannounce withdrawn providers from a queued snapshot. AddProviderJob captures all provided records before sending periodic updates. A withdrawal between polls is ignored.

Reconfirmed at HEAD 06ef0c7 before fixing. GitLab 1355 job 22651 returned a stopped provider from the queued batch.

SEC-45 review at 2491e75. Complete committed eviction even when the caller leaves. lan_metadata.rs admission commits inside spawn_blocking but retired alias cleanup occurs only after awaiting successful final verification. Cancellation or error can strand both the old answer and advertisement.

Reconfirmed at HEAD f530f15 before fixing. GitLab 1358 job 22963. Both dropped waiter and postcommit error retained the old answer at sequence 2.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Withdrawal quorum failure and queued provider withdrawal passed. See the latest cancellation follow-up.

GitLab pipeline 1359 passed all 114 scheduled jobs on e77163e, including cargo-test 23080. Cancellation and postcommit errors retired the old answer and publication.
<!-- SECTION:NOTES:END -->
