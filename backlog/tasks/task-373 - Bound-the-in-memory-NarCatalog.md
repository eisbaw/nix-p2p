---
id: TASK-373
title: Bound the in-memory NarCatalog
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T15:43:00Z'
labels:
  - hardening
  - review-2026-12
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1). daemon-core/src/catalog.rs:20-22, 128-145 says 'IN-MEMORY and UNBOUNDED'; every distinct URL token inserts a NarMeta; the disk cache cap does not evict it. Correlation miss already falls back to UpstreamPath.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Catalog has a cap with LRU eviction; test inserts past the cap and checks fallback
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (9bd544d, merge f580f9a): the in-memory NarCatalog is bounded with LRU eviction. Board was left To Do by an earlier close that only touched the commit; reconciled 2026-12-16.
<!-- SECTION:FINAL_SUMMARY:END -->
