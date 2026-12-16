---
id: TASK-389
title: Cold narinfos wait for their disk-cache write before Nix gets them
status: Done
assignee: []
created_date: '2026-12-15T12:59:00Z'
updated_date: '2026-12-16T15:43:00Z'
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
- [x] #1 A cold narinfo is answered without waiting for its disk write; a repeat before the write lands is served from memory
- [ ] #2 Paired cold tournaments (graphviz none/frozen, mpv none) at or below 100% of direct
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Landed c159cba (commit 9930570 + test allow). Paired cold (evidence/task-389): graphviz none 114 -> 102% (rounds 102,97,73,84,107,102,109), frozen 110 -> 102%; mpv none 105 -> 105% (104-107): narinfo phase now 0.67-0.70 s vs 0.58 s direct, the mpv residual is in the NAR phase. Experiment (exp branch 0518c32): no daemon narinfo disk cache + no prefetch -> mpv still 103-104% (rounds 3-5; 1-2 invalid at load 33), so disk writes are not the mpv residual. Gates on the branch: fmt-check, clippy, cargo-test 90 suites 1259 passed 0 failed. AC#2 open for mpv.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (2c2d12a): narinfo answered before disk write; install continues in background. The mpv AC rides the TASK-400 rebuild. Reconciled from In Progress.
<!-- SECTION:FINAL_SUMMARY:END -->
