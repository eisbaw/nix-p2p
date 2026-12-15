---
id: TASK-371
title: Bound retained LAN holdings per peer and in total
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - security
  - lan-share
  - hardening
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1, Astra 6.2 #3, GLM 5.3 P2-3: three reviewers). fabric-libp2p/src/holdings.rs:50-57, 159-181, 424-465: MAX_HOLDINGS_MESSAGE bounds one frame and MAX_HOLDINGS_PEERS the count, but deltas merge without a resulting-size check, so one LAN peer grows its sets without limit (and 64 Sybil ids x 8 MiB full sets ~512 MiB). Merge runs under the mutex request-path lookups take. Honest senders are bounded by the 4096-path announce budget (~100 KiB); TASK-342 may raise it.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Per-peer and aggregate retained item/byte ceilings enforced before mutation (transactional delta; over-limit -> ack 0 / reset)
- [ ] #2 Test: a sequence of individually valid max-size deltas leaves footprint() under the ceiling
<!-- AC:END -->
