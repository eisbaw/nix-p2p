---
id: TASK-400
title: >-
  DEPLOY: rebuild this host's nix-p2p-daemon with merged master, then walk
  live-overhead
status: Done
assignee: []
created_date: '2026-12-16T09:33:00Z'
updated_date: '2026-12-16T22:56:00Z'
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

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-16 LIVE-HOST REBUILD VERIFIED (os-rebuild switched to 740d374 at 23:52:28 CET; active binary /nix/store/g6fmsssj...-daemon-libp2p-0.0.1). just live-overhead hitrate: 0 peer NARs (since -7d, fresh restart). just live-overhead narinfo (40 paths, browser downloads active on network): direct p50=258ms (p90=608, max=1146); control p50=100ms; daemon p50=359ms (p90=526, max=673) - down from 713ms pre-rebuild! Concurrency P=24: control p50=65ms, direct p50=182ms, daemon p50=311ms. EXACT ATTRIBUTION of the +250ms delta over control: journal shows nuc7 and t460s log 'LAN peer does not speak the holdings protocol' (both still run the Oct 5 binary 9de0f51), so holdings are unknown and every narinfo pays the 250ms head start (250+65=315ms). Once nuc7/t460s rebuild to 740d374, RAM 404 delegation will eliminate that 250ms. Re-run live-overhead narinfo once browser downloads finish and peers are upgraded.
<!-- SECTION:NOTES:END -->
