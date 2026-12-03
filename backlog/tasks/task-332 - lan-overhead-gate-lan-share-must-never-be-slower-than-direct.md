---
id: TASK-332
title: 'lan-overhead gate: lan-share must never be slower than direct'
status: To Do
assignee: []
created_date: '2026-12-03T22:44:00Z'
labels:
  - performance
  - lan-share
  - gate
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Owner rule (2026-12-03): nix-p2p must speed Nix up, never slow every fetch down. Turn scripts/lan_overhead.py from a report into a gate: every lan-share arm (healthy, absent, unreachable, busy) is compared with the direct arm (Nix -> testproxy). Current state: control +30% on realise vs direct, healthy +73% vs control, unreachable ~60x (TASK-309 notes). Add the direct arm back to the default grid; keep the default run short (~3-5 min).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Default grid includes direct, control, healthy, unreachable (busy if cheap)
- [ ] #2 Fails when any lan-share arm exceeds direct by more than max(5%, 10 ms) at narinfo p50/p99 or closure realise; thresholds are named constants
- [ ] #3 Self-test proves the gate fails on a slow arm and passes on an equal one
- [ ] #4 Wired as a just recipe; not in just test (needs podman)
<!-- AC:END -->
