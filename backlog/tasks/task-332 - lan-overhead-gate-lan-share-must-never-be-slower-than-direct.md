---
id: TASK-332
title: 'lan-overhead gate: lan-share must never be slower than direct'
status: Done
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-04T01:52:00Z'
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
- [x] #1 Default grid includes direct, control, healthy, unreachable (busy if cheap)
- [x] #2 Fails when any lan-share arm exceeds direct by more than max(5%, 10 ms) at narinfo p50/p99 or closure realise; thresholds are named constants
- [x] #3 Self-test proves the gate fails on a slow arm and passes on an equal one
- [x] #4 Wired as a just recipe; not in just test (needs podman)
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
scripts/lan_overhead.py has direct/control/full/healthy/unreachable in the default grid, a gate_vs_direct (max(5%,10 ms)) that exits 1 on a slower arm, self-tests, median of 3 realises, and per-realise upstream logs. lan-overhead 20261204T014733Z (testproxy RTT 50 ms, 20 MiB/s; closure 33 paths, j16; realise = median of 3): direct 717 ms; control 702; full peer 251 (2.9x faster); healthy peer 541 (25% faster); unreachable (SIGSTOP) 31991.
<!-- SECTION:FINAL_SUMMARY:END -->
