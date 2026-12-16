---
id: TASK-401
title: 'The all-down holder hedge never fires: known_holders empties the list first'
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
labels:
  - performance
  - never-slower
  - bug
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi K3.1 Pro, GPT 6.2 Astra, Gemini 4 Carbon) 2026-12-16, verified by reading: Astra P1. fabric-libp2p/src/fabric.rs:534-546 removes unusable peers from known_holders; the composition root (daemon-core/src/run.rs:145-158) discards EMPTY lists, so BoundedRawPeer receives None, not Some(0) - the holder-frozen-after-narinfo case gets the full 1 s header grace instead of hedging at once. The unit test injects Some(0) directly and misses the wiring. Preserve the three-way distinction: no information / nobody listed it / nonempty reported holders all unusable.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A real libp2p holder frozen after the raw narinfo, before the NAR: the upstream hedge starts at t=0 (timestamp the upstream open)
- [ ] #2 Nobody-listed-it and no-information keep their current distinct handling (no behavior change beyond the hedge)
<!-- AC:END -->
