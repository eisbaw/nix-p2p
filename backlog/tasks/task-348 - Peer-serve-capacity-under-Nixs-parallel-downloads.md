---
id: TASK-348
title: Peer serve capacity under Nix's parallel downloads
status: In Progress
assignee: []
created_date: '2026-12-05T02:16:00Z'
updated_date: '2026-12-05T07:43:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-341 (mpv, 1 ms LAN, peer holds the closure): warm realise 80-87% of direct against 54% earlier; the upstream NARs were 13 'provider declined to serve' (the peer's serve gate is full under 16 parallel jobs) and 14 'substream NotOpened', each followed by fallback. Make a holder serve the parallelism Nix actually uses (serve gate size, substream limits, yamux settings), and split load between peer and upstream when the peer is saturated.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 mpv full warm <= 54% of direct at 1 ms LAN
- [ ] #2 No 'declined to serve' or 'NotOpened' fallbacks at Nix's default parallelism with one healthy peer
- [ ] #3 Cause and limits documented
<!-- AC:END -->
