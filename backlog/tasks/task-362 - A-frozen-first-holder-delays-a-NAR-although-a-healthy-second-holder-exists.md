---
id: TASK-362
title: A frozen first holder delays a NAR although a healthy second holder exists
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #6, #7). daemon-core/src/peer_source.rs:93-111, 386-415, 443-452; daemon-core/src/discovery.rs:1287-1334. Records/offers are tried serially; the stream-open cancel predicate is holders.iter().any(peer_usable), so a healthy OTHER holder keeps a stalled attempt alive; per-attempt timeouts are not bounded by one request deadline. Also: one peer's raw-size header larger than the signed NarSize returns SourceError::TooLarge for the whole request, skipping honest holders and the upstream.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Stream open is cancelled on the selected peer going unusable, not any holder
- [ ] #2 One pre-commit deadline bounds all peer attempts; failover to the next holder or upstream is staggered within it
- [ ] #3 A size header that disagrees with the signed NarSize is a bad offer for that peer only; test: two holders, first lies, second serves
<!-- AC:END -->
