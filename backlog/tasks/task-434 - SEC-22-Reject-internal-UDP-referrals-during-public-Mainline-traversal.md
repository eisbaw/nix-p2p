---
id: TASK-434
title: SEC-22 Reject internal UDP referrals during public Mainline traversal
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. vendor/mainline/src/rpc.rs accepts closer nodes. rpc/iterative_query.rs sends a DHT query and ping before the TCP destination checks in TASK-427. Test only in an isolated network.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm SEC-22 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Refer a client to separate loopback, private and link-local UDP canaries and assert no probes arrive. Verify permitted referrals and explicitly configured bootstrap and test endpoints still work.
<!-- AC:END -->
