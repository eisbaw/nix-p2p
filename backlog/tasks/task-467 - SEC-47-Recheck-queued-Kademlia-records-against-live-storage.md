---
id: TASK-467
title: SEC-47 Recheck queued Kademlia records against live storage
status: Done
assignee: []
created_date: '2026-12-18T03:02:00Z'
updated_date: '2026-12-18T04:28:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2dc3602. Re-confirm against current HEAD before fixing. vendor/libp2p-kad jobs.rs collects owned records across polls. An older queued value can overwrite replication of a new tombstone or remove its live replacement.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-47 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Pause a replication batch after the first result. Change the pending record. Ensure only current live content can be sent and that a stale expiry never removes refreshed data.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 06ef0c7 before fixing. GitLab 1355 job 22651 queued value 1 after value 2 replaced it.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Replacement and withdrawal between polls both took effect before delivery.
<!-- SECTION:NOTES:END -->
