---
id: TASK-382
title: testproxy forwards chunked framing as NAR bytes
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - testing
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #17). testproxy/src/http.rs:499-519, proxy.rs:383-400, 542-665: Transfer-Encoding: chunked is not decoded/rejected; clean EOF accepted as complete without Content-Length; metadata read_to_end unbounded.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Chunked is decoded or rejected; declared length enforced; test first response and cache hit
<!-- AC:END -->
