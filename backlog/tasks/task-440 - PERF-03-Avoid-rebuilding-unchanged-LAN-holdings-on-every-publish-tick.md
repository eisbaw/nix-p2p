---
id: TASK-440
title: PERF-03 Avoid rebuilding unchanged LAN holdings on every publish tick
status: Done
assignee: []
created_date: '2026-12-17T22:39:00Z'
updated_date: '2026-12-18T10:00:00Z'
labels:
  - performance
  - performance-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs calls holdings every 200 ms even with no peers. daemon-libp2p/src/lan_metadata.rs rebuilds ordered sets under locks. Related TASK-335 and TASK-404.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm PERF-03 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Measure rebuilds and lock time with a large unchanged store and zero or one connected peer. Avoid repeated full walks while still propagating mutations, quiet-state changes and initial snapshots.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect perf03. The regression failed before production changes in job 20355.

GitLab pipeline 1371 passed all 114 scheduled and two manual jobs on 2474725, including cargo-test 24409. 100000-entry publisher recorded lock-held walk duration and one rebuild for three snapshots. Zero peers defer traversal and connected control plus mutation tests passed.
<!-- SECTION:NOTES:END -->
