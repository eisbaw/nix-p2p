---
id: TASK-483
title: PERF-28 Avoid rescanning public grants on each content key lookup
status: Done
assignee: []
created_date: '2026-12-18T09:03:00Z'
updated_date: '2026-12-18T11:22:00Z'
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
- [x] #1 Re-confirm PERF-28 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Use counting tests at two sizes, verify exact membership on grant, append failure, reload and key removal. Maintain one source of truth under the existing lock without exposing an enumeration API.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 58ef9a1 before fixing. Source inspection verified copying every key under the mutex and deriving until a match on each probe. The 16 and 128 grant test in GitLab 1372 covers 904 and 57408 operations respectively by construction, pending CI.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 24529 exposed grant work growth from 904 to 57408 operations. Indexed lookup and failed write controls passed.
<!-- SECTION:NOTES:END -->
