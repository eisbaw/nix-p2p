---
id: TASK-458
title: SEC-42 Bound live provider sequence state without forgetting guarded keys
status: In Progress
assignee: []
created_date: '2026-12-18T00:48:00Z'
updated_date: '2026-12-18T02:39:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 098afda. Re-confirm against current HEAD before fixing. announcer.rs DurableSeqFloor grows without a runtime cap and persist.rs discards live counters over the reload cap. Related TASK-188 covered reload sizing.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-42 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Test live overflow and expired churn. Reject new live overflow without evicting guards. Fail closed on oversized live reload and retain highest counters across restart.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. 4097 counters retained at cap 4096, failed churn reclaim and oversized checked reload silently truncated live state.
<!-- SECTION:NOTES:END -->
