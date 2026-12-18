---
id: TASK-456
title: SEC-39 Recheck provider expiry after concurrent lookup
status: Done
assignee: []
created_date: '2026-12-18T00:48:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 098afda. Re-confirm against current HEAD before fixing. directory.rs captures now before join_all. A slow second fetch can make the first answer stale before admission.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-39 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Delay a sibling fetch past expiry and ensure no expired result is returned or persisted. Keep a live control.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. 8 returned and saved instead of 7 after delayed sibling.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. A delayed sibling excluded expired answers from both the result and durable snapshot.
<!-- SECTION:NOTES:END -->
