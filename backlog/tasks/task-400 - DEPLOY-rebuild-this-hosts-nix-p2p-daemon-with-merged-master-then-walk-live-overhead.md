---
id: TASK-400
title: >-
  DEPLOY: rebuild this host's nix-p2p-daemon with merged master, then walk
  live-overhead
status: To Do
assignee: []
created_date: '2026-12-16T09:33:00Z'
labels:
  - performance
  - deployment
  - owner-action
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Real-host measurement (evidence/task-347/live/, 2026-12-16): the deployed daemon (started 2026-12-15 15:02, pre-session binary) is 3.5x direct on cold narinfos (p50 713 vs 206 ms) and 17x at concurrency 24 (2898 vs 173 ms) against real cache.nixos.org; hitrate shows 0 peer NARs served in 7d (180 directory misses). Every cold-path fix of 2026-12-14..16 (delegation TASK-396, public head start TASK-391, in-flight sharing TASK-395, sampling retirement TASK-394, absolute NAR URLs TASK-390, answer-before-write TASK-389, the unreachable stall TASK-399/399b) is NOT in that binary. OWNER ACTION (agent has no sudo; the unit is NixOS-generated): rebuild the host nixos config with this flake at master and nixos-rebuild switch. Then walk: just live-overhead narinfo (expect the daemon arm near control) and just live-overhead hitrate. Also note the tunnel peers (10.200.200.x) run the same old binary - they need the same rebuild for peer hits to appear in hitrate.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Deployed daemon rebuilt from merged master (nixos-rebuild switch by the owner)
- [ ] #2 just live-overhead narinfo: daemon arm within the gate margin of direct/control
- [ ] #3 hitrate shows peer NARs served once the tunnel peers are also updated
<!-- AC:END -->
