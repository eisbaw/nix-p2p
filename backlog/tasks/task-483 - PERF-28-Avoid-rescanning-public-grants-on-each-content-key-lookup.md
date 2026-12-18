---
id: TASK-483
title: PERF-28 Avoid rescanning public grants on each content key lookup
status: To Do
assignee: []
created_date: '2026-12-18T09:03:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2474725. Re-confirm against current HEAD before fixing. contains_content_key copies all allowlisted keys and repeats the derivation for each announced record. Full renewal repeats this quadratic work across two authorization checks. TASK-438 covers disk appends only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-28 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Use counting tests at two sizes, verify exact membership on grant, append failure, reload and key removal. Maintain one source of truth under the existing lock without exposing an enumeration API.
<!-- AC:END -->
