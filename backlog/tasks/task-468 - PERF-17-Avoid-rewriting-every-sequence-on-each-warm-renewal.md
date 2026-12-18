---
id: TASK-468
title: PERF-17 Avoid rewriting every sequence on each warm renewal
status: To Do
assignee: []
created_date: '2026-12-18T03:43:00Z'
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
- [ ] #1 Re-confirm PERF-17 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Count durable bytes for 16 versus 32 warm keys. Bound total traffic linearly, maintain atomic recovery, bounded compaction and save-before-publish.
<!-- AC:END -->
