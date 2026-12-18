---
id: TASK-466
title: PERF-15 Read testproxy headers in bounded chunks
status: Done
assignee: []
created_date: '2026-12-18T02:46:00Z'
updated_date: '2026-12-18T05:28:00Z'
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
- [x] #2 If confirmed, fix with a failing regression first. Count reads and timeout updates on a 60 KiB head. Preserve deadline, delimiter across chunks and the exact size cap.
- [x] #3 Re-confirm PERF-15 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Count scanned bytes with highly fragmented input. Require linear work, split terminator support and exact limit before body bytes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. 61466 reads and timeout changes for a ready 60 KiB head. Oversize terminator accepted.

PERF-15 review at 2491e75. Bound fragmented response header scanning. testproxy/src/http.rs rescans all prior bytes on every upstream read and accepts a terminator beyond the limit in the last chunk.

Reconfirmed at HEAD f530f15 before fixing. GitLab 1358 job 22963. Response scan and over-limit terminator tests both failed.

GitLab pipeline 1359 passed all 114 scheduled jobs on e77163e, including cargo-test 23080. Request and response fragmentation and exact limits passed.
<!-- SECTION:NOTES:END -->
