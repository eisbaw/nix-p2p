---
id: TASK-387
title: 'Restarted daemons: LAN holdings claim a custom path is held nowhere'
status: In Progress
assignee: []
created_date: '2026-12-15T09:39:00Z'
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
- [ ] #1 A starting node pushes no holdings until it knows them
- [ ] #2 A NAR nobody lists asks the directory; the at-once fallback needs a listed holder that is down
- [ ] #3 e2e libp2p-lan-custom-build passes (twice in a row)
- [ ] #4 No VM tournament arm regresses beyond noise
<!-- AC:END -->
