---
id: TASK-378
title: Known-custom paths must not race upstream past the head start
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - privacy
  - lan-share
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 P0; GLM 5.3 lists it as a documented residual). daemon-libp2p/src/lan_metadata.rs:1497-1538, 1645-1684: a custom holdings bit skips no head start, but once the timer fires the race polls upstream.fetch_within, disclosing the custom store hash. PRD: custom hashes stay in the pool. The privacy test at ~:1976 uses an instantly-ready LAN answer. Performance note: a LAN-only custom path has no upstream copy, so the upstream request is pure cost too.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A path known custom from holdings never reaches the upstream (LAN-only branch with its own timeout and refusal)
- [ ] #2 Test asserts against the origin request log for a delayed and a non-answering custom holder
<!-- AC:END -->
