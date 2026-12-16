---
id: TASK-382
title: testproxy forwards chunked framing as NAR bytes
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T15:03:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e6206cc (commit 6fc17c7). testproxy refuses Transfer-Encoding responses before forwarding/caching; metadata bounded at 1 MiB with exact Content-Length required; the NAR path already enforced length. 2 e2e + 3 unit tests, bite evidence per change.
<!-- SECTION:FINAL_SUMMARY:END -->
