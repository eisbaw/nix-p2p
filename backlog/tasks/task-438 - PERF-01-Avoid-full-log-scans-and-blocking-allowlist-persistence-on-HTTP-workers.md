---
id: TASK-438
title: >-
  PERF-01 Avoid full log scans and blocking allowlist persistence on HTTP
  workers
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - performance
  - performance-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. daemon-core/src/server.rs calls learn synchronously. daemon-core/src/public_allowlist.rs locks, reads and counts the committed log then syncs each signer grant. Total read volume can grow quadratically. Related TASK-102 and TASK-423.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm PERF-01 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Measure bytes read as grant count doubles. Verify unrelated HTTP requests progress during blocked persistence, and preserve atomicity, signer checks, capacity limits and torn-tail recovery.
<!-- AC:END -->
