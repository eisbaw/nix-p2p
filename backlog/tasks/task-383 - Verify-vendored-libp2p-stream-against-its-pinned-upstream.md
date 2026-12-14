---
id: TASK-383
title: Verify vendored libp2p-stream against its pinned upstream
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - security
  - supply-chain
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (GLM 5.3 P2-4). vendor/libp2p-stream carries security-relevant ConnectionId deltas; README records checksum/commit but no gate checks drift outside the deltas (mainline has scripts/check-mainline-client-only.py).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A just guard fails when vendored code differs from the pinned upstream outside the documented delta
<!-- AC:END -->
