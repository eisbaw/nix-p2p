---
id: TASK-468
title: PERF-17 Avoid rewriting every sequence on each warm renewal
status: Done
assignee: []
created_date: '2026-12-18T03:43:00Z'
updated_date: '2026-12-18T05:28:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2491e75. Re-confirm against current HEAD before fixing. LocalLanMetadata::refresh publishes every distinct warm key. Each DurableSeqFloor commit synchronously replaces all N counters, causing quadratic disk traffic. TASK-461 addressed executor blocking only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-17 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Count durable bytes for 16 versus 32 warm keys. Bound total traffic linearly, maintain atomic recovery, bounded compaction and save-before-publish.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f530f15 before fixing. GitLab 1358 job 22963. 20608 bytes at 16 keys and 81152 at 32.

GitLab pipeline 1359 passed all 114 scheduled jobs on e77163e, including cargo-test 23080. Confirmed 16/32 durable byte growth bound, checkpoint compaction and recovery controls.
<!-- SECTION:NOTES:END -->
