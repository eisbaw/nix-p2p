---
id: TASK-478
title: PERF-25 Bound saturated replay floor scans and report incomplete lookup
status: Done
assignee: []
created_date: '2026-12-18T07:06:00Z'
updated_date: '2026-12-18T08:49:00Z'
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
- [x] #1 Re-confirm PERF-25 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Sweep at most once per batch, keep live guards and return unavailable for incomplete empty lookups. Preserve valid positive answers.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD f93ae52 before fixing. Matching sources unchanged from ca15947, GitLab 1366 job 23860 failed. One fanout swept seven times and empty refused lookup returned Miss.

GitLab 1368 on 9d3a505 passed 114 scheduled jobs including cargo-test 24095. Capacity miss, live answer, expiry, spoof rejection and one sweep per batch passed.
<!-- SECTION:NOTES:END -->
