---
id: TASK-486
title: SEC-56 Bound retained correlation fields and narinfo index record size
status: To Do
assignee: []
created_date: '2026-12-18T09:15:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at d740002. Re-confirm against current HEAD before fixing. Large upstream URL tokens, hashes and store paths are retained without a byte limit. The replay limit assumes a maximum 512 byte record. TASK-373 bounds counts only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-56 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Prove upper bounds for retained fields, compacted and appended record size and restart. Preserve private URL fail-closed behavior and valid public controls.
<!-- AC:END -->
