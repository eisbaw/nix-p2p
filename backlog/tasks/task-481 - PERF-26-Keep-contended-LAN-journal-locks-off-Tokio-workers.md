---
id: TASK-481
title: PERF-26 Keep contended LAN journal locks off Tokio workers
status: Done
assignee: []
created_date: '2026-12-18T08:20:00Z'
updated_date: '2026-12-18T10:00:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 9d3a505. Re-confirm against current HEAD before fixing. Cached reads and status paths take the same blocking mutex used during journal sync and compaction. PERF-24 only covers startup probes.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-26 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Prove unrelated work progresses during a held writer lock, keep recency and retirement checks consistent.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 85dc188 before fixing. Source inspection and separate regression checkpoint in pipeline 1370. cached_answer calls touch synchronously while writers hold the alias mutex through sync. CI result pending.

GitLab pipeline 1371 passed all 114 scheduled and two manual jobs on 2474725, including cargo-test 24409. Job 24291 failed on contended alias touch. Tokio remained responsive during a held writer.
<!-- SECTION:NOTES:END -->
