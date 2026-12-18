---
id: TASK-463
title: SEC-44 Bound Kademlia replication skip tracking
status: To Do
assignee: []
created_date: '2026-12-18T02:46:00Z'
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
- [ ] #1 Re-confirm SEC-44 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Drive rejected remote writes with distinct large keys. Bound bytes and count without disabling replication. Check periodic reset.
<!-- AC:END -->
