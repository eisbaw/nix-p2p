---
id: TASK-336
title: Prefetch the next closure level's narinfos from References
status: To Do
assignee: []
created_date: '2026-12-03T22:44:00Z'
labels:
  - performance
dependencies:
  - TASK-332
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Nix resolves a closure level by level, paying one round trip per level. The daemon sees each narinfo's References line and can fetch the referenced narinfos in parallel before Nix asks, so a closure resolves faster through nix-p2p than direct. Bounded fan-out and budget; prefetched entries go to the narinfo disk cache.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Closure realise through the daemon is faster than direct in the lan-overhead gate's absent-peer arm
- [ ] #2 Prefetch is bounded (fan-out, depth, bytes) and never delays the request that triggered it
<!-- AC:END -->
