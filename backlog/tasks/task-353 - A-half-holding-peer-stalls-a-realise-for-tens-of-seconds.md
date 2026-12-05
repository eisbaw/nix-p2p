---
id: TASK-353
title: A half-holding peer stalls a realise for tens of seconds
status: In Progress
assignee: []
created_date: '2026-12-05T15:06:00Z'
updated_date: '2026-12-05T19:37:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-310
  - TASK-339
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-352 (evidence/task-352/RESULTS.md, 'Half-arm stall'). VM tournament half arm, cold: graphviz 1 ms 47.9 s (605% of direct, after the redirect) and graphviz 20 ms 30.8 s (940%, master daemon). The consumer commits to raw NARs that the peer is still admitting. On the peer each 'LAN custom metadata published' costs verified_ms 12-17 s plus announce 5-14 s, serially, under host load, and the tournament's peer_holds settle rule (6 s without a new publication) ends inside that. The consumer nevertheless sees holders=1, gets the LAN narinfo in ~7 ms (from_lan=true, head_start_ms=20), rewrites it to raw and asks for the raw NAR. kad get_providers is terminal in 5-8 ms, yet PeerFabricNarSource logs 'discovered N provider record(s)' 5-38 s later (NAR-HEADERS headers_ms 5674/10513/29119/38421), each ~1.5 s after the peer publishes that path. That outlives the 5 s DiscoveryBudget deadline with no 'p2p miss', so the wait is in phase 2 (get_record, fabric-libp2p/src/directory.rs resolve) or in the peer answering only once admission finishes. In the master 20 ms run the same root showed as a 28.8 s body stall. A fallback would not help today: the narinfo is already raw, so the upstream fallback asks for /nar/<narhash>.nar and gets 404 (TASK-310). Related: TASK-339 (raw URL lost on restart).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Holdings and the LAN narinfo answer do not claim a path before its provider record (and verified supply) exists
- [ ] #2 A raw peer NAR request is bounded (header and body) and falls back within that bound to a source that serves the raw URL (upstream file with a narinfo Nix accepts, or a clean error Nix falls back on), never an upstream 404 on /nar/<narhash>.nar
- [ ] #3 VM tournament half arm (graphviz 1 ms and 20 ms, mpv 1 ms) has no realise over 2x direct from a peer wait; the harness waits until the peer has admitted its share (or measures the in-admission case as its own arm)
<!-- AC:END -->
