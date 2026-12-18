---
id: TASK-476
title: PERF-23 Avoid draining cached testproxy NARs on HEAD and disconnect
status: In Progress
assignee: []
created_date: '2026-12-18T07:06:00Z'
updated_date: '2026-12-18T07:33:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 87c64c1. Re-confirm against current HEAD before fixing. Proxy cached hits read the entire file even when there is no body consumer. Fixture origin also reads full bytes for HEAD.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-23 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Check thread read counts and correct lengths for HEAD. Avoid needless cached reads while preserving upstream cache fills.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f93ae52 before fixing. Matching sources unchanged from ca15947, GitLab 1366 job 23860 failed. Cached and origin HEAD each read 8388698 bytes.
<!-- SECTION:NOTES:END -->
