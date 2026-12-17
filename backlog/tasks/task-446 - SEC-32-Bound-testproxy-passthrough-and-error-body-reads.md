---
id: TASK-446
title: SEC-32 Bound testproxy passthrough and error body reads
status: To Do
assignee: []
created_date: '2026-12-17T23:02:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. testproxy/src/proxy.rs serve_passthrough and forward_status use unbounded reads and lose status or errors.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-32 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Test oversized, truncated and dripping bodies, preserving valid error statuses.
<!-- AC:END -->
