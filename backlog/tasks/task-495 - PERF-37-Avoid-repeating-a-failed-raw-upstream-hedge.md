---
id: TASK-495
title: PERF-37 Avoid repeating a failed raw upstream hedge
status: In Progress
assignee: []
created_date: '2026-12-18T10:00:00Z'
updated_date: '2026-12-18T10:01:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at d82c9e4. Re-confirm against current HEAD before fixing. Production composition in run.rs can retry an upstream failure returned by BoundedRawPeer via FallbackNarSource. TASK-334 implemented the hedge.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-37 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Count upstream attempts with a down holder and error. Preserve peer wins, normal misses and private isolation.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f2bbb36 before fixing. run.rs wires the same raw upstream inside BoundedRawPeer and as the secondary. A hedged upstream error reaches the retry arm in discovery.rs. MR !30 counts calls.
<!-- SECTION:NOTES:END -->
