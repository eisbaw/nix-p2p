---
id: TASK-470
title: SEC-49 Bound Kademlia referrals per response
status: To Do
assignee: []
created_date: '2026-12-18T04:31:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at e77163e. Re-confirm against current HEAD before fixing. A single FindNode, GetProviders or GetValue closer peer list can induce hundreds of sequential dial attempts after fast failures. SEC-48 caps addresses per peer only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-49 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Limit distinct closer peers before insertion and query processing. Exercise oversized replies and preserve provider results.
<!-- AC:END -->
