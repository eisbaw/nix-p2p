---
id: TASK-445
title: SEC-30 Bound foreground prefetch history for leaf requests
status: In Progress
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-17T23:26:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. daemon-core/src/prefetch.rs inserts foreground responses beyond MAX_SEEN when there are no references.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-30 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Fill history then serve distinct leaf responses. Check the bound on every insertion.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec30. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.
<!-- SECTION:NOTES:END -->
