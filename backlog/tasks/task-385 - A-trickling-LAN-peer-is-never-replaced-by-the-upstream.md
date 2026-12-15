---
id: TASK-385
title: A trickling LAN peer is never replaced by the upstream
status: To Do
assignee: []
created_date: '2026-12-15T00:26:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-362
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the cross-model review (GPT 6.1 Sol) of branch task-353 at ea88aaa (#6). raw_fallback.rs BoundedRawPeer: tokio::time::timeout(idle, peer_body.frame()) per frame; a peer sending a small chunk every 900 ms never trips the 1 s idle bound, so a NAR the upstream would deliver in seconds takes minutes; empty data frames also reset the timer. Same class as TASK-362 (one request deadline over all peer attempts).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Progress is measured in bytes; empty frames do not count
- [ ] #2 A peer whose projected finish is later than the upstream estimate (measured upstream bandwidth) is continued from the upstream
- [ ] #3 Test: 900 ms trickle -> continued from upstream within the estimate
<!-- AC:END -->
