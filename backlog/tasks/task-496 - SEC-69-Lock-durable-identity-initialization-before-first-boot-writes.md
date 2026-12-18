---
id: TASK-496
title: SEC-69 Lock durable identity initialization before first boot writes
status: To Do
assignee: []
created_date: '2026-12-18T10:01:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at f2bbb36. Re-confirm against current HEAD before fixing. resolve_durable_identity_seed checks Fresh before the fabric acquires StateDirLock. A competing first boot may replace the active identity and reset sequence and provider floors. TASK-474 handles the separate LAN supply writer and TASK-188 the running fabric.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-69 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Hold the production lock on a fresh directory, prove a second initializer cannot write and verify safe initial boot and restart after release.
<!-- AC:END -->
