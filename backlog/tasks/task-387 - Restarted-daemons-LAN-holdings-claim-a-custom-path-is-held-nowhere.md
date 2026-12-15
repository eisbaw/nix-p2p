---
id: TASK-387
title: 'Restarted daemons: LAN holdings claim a custom path is held nowhere'
status: Done
assignee: []
created_date: '2026-12-15T09:39:00Z'
updated_date: '2026-12-15T09:52:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
e2e libp2p-lan-custom-build failed its two restart checks ('producer supply survives restart', 'sharing-disabled consumer obtains the custom output') at every commit tested (a48e003, 4855bd4, master 2026-12-15), Nix getting a 404 for nar/<narhash>.nar of a custom path. Debug logs: the consumer's p2p source said 'no live LAN peer holds ... (holdings)' because (1) a starting producer pushed holdings before its store index + persisted aliases were in, and (2) the restarted consumer was connected only to a third node (which pushed a set without the path) while the producer was mDNS-discovered but not yet connected; known_holders over connected peers gave Some([]) -> fail at once.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A starting node pushes no holdings until it knows them
- [x] #2 A NAR nobody lists asks the directory; the at-once fallback needs a listed holder that is down
- [x] #3 e2e libp2p-lan-custom-build passes (twice in a row)
- [x] #4 No VM tournament arm regresses beyond noise
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed 1a769de (commit 685239f). HoldingsSource::holdings returns None until LocalLanMetadata's first store index + persisted aliases are in (nothing pushed meanwhile; test a_starting_node_pushes_no_holdings_until_it_knows_them fails with the old push: Some(false) instead of None). PeerFabricNarSource falls back at once only when peers list the NAR and all are down; an empty list asks the directory (unit test updated: down listed holder -> no directory; nobody lists -> directory). e2e libp2p-lan-custom-build 37/37 twice (failed its two restart checks at a48e003, 4855bd4 and master before); private-bootstrap 38/38, cross-host-serve 12/12, zeroconfig 14/14, isolation-bridge 8/8. Gates: fmt-check, clippy, cargo-test 90 suites 1253 passed 0 failed. Tournament graphviz 1 ms medians of 3 (% of direct c/w): none 116/92, half 105/95, full 62/58, frozen 103/95 (evidence/task-364).
<!-- SECTION:FINAL_SUMMARY:END -->
