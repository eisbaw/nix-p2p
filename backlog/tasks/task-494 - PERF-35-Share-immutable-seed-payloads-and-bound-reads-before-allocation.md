---
id: TASK-494
title: PERF-35 Share immutable seed payloads and bound reads before allocation
status: To Do
assignee: []
created_date: '2026-12-18T09:51:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 15d13cd. Re-confirm against current HEAD before fixing. The daemon reads all configured seed files before checking size and deep copies them for the supplier, authorization and periodic renewal. TASK-191 concerned a separate store-backed supplier.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-35 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Test bounded oversized file reads and a single retained payload allocation across serving, authorization and renewal. Keep public verification and mismatched digest rejection.
<!-- AC:END -->
