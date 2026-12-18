---
id: TASK-471
title: PERF-18 Avoid rewriting LAN aliases for every admission and retirement
status: Done
assignee: []
created_date: '2026-12-18T04:31:00Z'
updated_date: '2026-12-18T06:22:00Z'
labels:
  - performance
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at e77163e. Re-confirm against current HEAD before fixing. LanAliases clones and persists all aliases for each changed key. Startup and mass GC at 4096 paths serialize over 16 million entries together. PERF-17 covers a different sequence file.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm PERF-18 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Measure durable growth over admissions and retirements. Bound incremental work and verify reopen, eviction and failure semantics.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Measure both files at e77163e. BoundedLanStore also writes the complete AvailabilityIndex on each mutation of the same paths. Preserve existing legacy load and failure behavior.

Reconfirmed at HEAD 167b907 before fixing. GitLab 1360 job 23197 failed. 32 admissions wrote 528 aliases and 528 registrations. Retirement wrote 496 each and copied 560 aliases.

GitLab pipeline 1361 passed all 114 scheduled jobs on acdb3e7, including cargo-test 23314. Incremental writes, interrupted eviction prefixes, legacy migration, compaction, external growth and recovery passed.
<!-- SECTION:NOTES:END -->
