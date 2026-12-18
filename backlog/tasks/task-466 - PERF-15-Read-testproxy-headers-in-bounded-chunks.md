---
id: TASK-466
title: PERF-15 Read testproxy headers in bounded chunks
status: In Progress
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T02:59:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 99f5d25. Re-confirm against current HEAD before fixing. testproxy/src/http.rs parse_request sets SO_RCVTIMEO and reads one byte each iteration. A 64 KiB header costs around 131000 socket operations.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-15 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Count reads and timeout updates on a 60 KiB head. Preserve deadline, delimiter across chunks and the exact size cap.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. 61466 reads and timeout changes for a ready 60 KiB head. Oversize terminator accepted.
<!-- SECTION:NOTES:END -->
