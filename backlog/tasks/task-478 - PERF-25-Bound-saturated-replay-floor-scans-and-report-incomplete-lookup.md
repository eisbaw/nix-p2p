---
id: TASK-478
title: PERF-25 Bound saturated replay floor scans and report incomplete lookup
status: To Do
assignee: []
created_date: '2026-12-18T07:06:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 87c64c1. Re-confirm against current HEAD before fixing. An over-capacity fanout repeats full slot scans on each provider and can turn valid signed providers into an authoritative Miss. TASK-459 covers batching writes only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm PERF-25 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Sweep at most once per batch, keep live guards and return unavailable for incomplete empty lookups. Preserve valid positive answers.
<!-- AC:END -->
