---
id: TASK-329
title: 'Podman harness: profile lan-share overhead and reproduce first-priority stalls'
status: In Progress
assignee: []
created_date: '2026-12-03T20:23:00Z'
updated_date: '2026-12-03T20:30:00Z'
labels:
  - profiling
  - lan-share
  - e2e
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
With lan-share as the first-priority substituter the owner sees stalls and lag on his own machines. The live-host run (docs/profiling.md, 2026-10-07) points at per-narinfo cold overhead: TASK-309 (serial LAN metadata lookup scanning /nix/store under a global lock; 20 s LAN metadata timeout), TASK-314 (leaf narinfos never disk-cached), TASK-310 (declined/unreachable peer becomes a 404), TASK-311 (peers decline as Busy under Nix's 16 jobs). Build a reproducible rootless-podman harness (scripts/lan_overhead.py, just lan-overhead) on the scripts/e2e_lan_custom.py pod pattern, with the in-pod testproxy as a shaped WAN upstream. Reports only; gates nothing.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Arms: Nix->testproxy direct; Nix->upstream-only daemon (control); Nix->lan-share daemon first priority with peer healthy, peer absent, peer unreachable (blackholed), peer busy
- [ ] #2 Axes: peer /nix/store size (small vs ~50k synthetic paths) and concurrency sweep including 16
- [ ] #3 Reports per arm: narinfo p50/p90/p99/max, count of requests >1 s, closure realise wall time, timeout hits from daemon logs; integer ms, JSON + human summary
- [ ] #4 Upstream shaping is asserted (injected RTT recovered), not assumed
- [ ] #5 --self-test covers the parsing/verdict code and runs without containers
- [ ] #6 First run recorded in docs/profiling.md, stating whether the owner's stall is reproduced and which of TASK-309/310/311/314 it attributes it to
<!-- AC:END -->
