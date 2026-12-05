---
id: TASK-347
title: Daemon's own upstream fetch is slower than direct
status: In Progress
assignee: []
created_date: '2026-12-05T02:16:00Z'
updated_date: '2026-12-05T02:16:00Z'
labels:
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-341: the 'none' arm (lan-share daemon, no peer holds anything) is 108-120% of direct cold in every VM tournament run, master included, and lan-overhead run 2 failed on narinfo p50 because the daemon's own upstream fetch took 100-155 ms against ~50 ms direct (no LAN holder, no head start). Find where the time goes between Nix -> daemon -> upstream (connection reuse, TLS/HTTP setup, narinfo cache path, rewrite, LAN lookup work on the request path) and remove it. Measure with lan-overhead (none/unreachable arms) and the VM tournament none arm, iterating cheaply (one repeat, few arms).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Cause identified with timing evidence
- [ ] #2 VM tournament 'none' arm within noise of direct cold and warm (graphviz and mpv)
- [ ] #3 lan-overhead narinfo p50 for none/unreachable within the gate in 3 of 3 runs
<!-- AC:END -->
