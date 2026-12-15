---
id: TASK-389
title: Cold narinfos wait for their disk-cache write before Nix gets them
status: In Progress
assignee: []
created_date: '2026-12-15T12:59:00Z'
labels:
  - performance
  - lan-share
dependencies: []
references:
  - evidence/task-352-paired
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Paired VM tournament (direct cold realise right before each nix-p2p cold realise): cold none 114% (graphviz, 7 rounds), frozen 110%, mpv none 105% (5 rounds, 104-107). Nix's narinfo phase through the daemon was longer than direct (mpv 0.72-3.3 s vs 0.55-0.63 s). Ruled out with experiments: prefetch (off: same), daemon runtime stalls (100 ms heartbeat), nix-daemon DB contention, TCP_NODELAY (already set). Cause from daemon timings: NarinfoDiskCache awaited spawn_blocking(install) before answering; under a burst of ~20 cold narinfos each waited ~100 ms (install_ms 96-102) and one 0.85 s before its install started, on Nix's critical path. Direct Nix has no such step.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A cold narinfo is answered without waiting for its disk write; a repeat before the write lands is served from memory
- [ ] #2 Paired cold tournaments (graphviz none/frozen, mpv none) at or below 100% of direct
<!-- AC:END -->
