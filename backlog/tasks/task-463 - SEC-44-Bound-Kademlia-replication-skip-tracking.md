---
id: TASK-463
title: SEC-44 Bound Kademlia replication skip tracking
status: Done
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T04:27:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 99f5d25. Re-confirm against current HEAD before fixing. libp2p-kad 0.49 calls job.skip on every unique PUT_VALUE key before checking admission. Even rejected records accumulate keys in the skipped HashSet between replication jobs.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-44 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Drive rejected remote writes with distinct large keys. Bound bytes and count without disabling replication. Check periodic reset.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. 5000 rejected records retained 5000 keys totalling 2560000 bytes.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Rejected writes retain no skip hints. The live hint budget and periodic reset passed.
<!-- SECTION:NOTES:END -->
