---
id: TASK-406
title: 'OPTIONAL: 302 the race-won upstream narinfo so Nix skips the daemon relay'
status: Done
assignee: []
created_date: '2026-12-16T13:46:00Z'
updated_date: '2026-12-16T14:11:00Z'
labels:
  - performance
  - lan-share
  - owner-decision
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Final attribution of cold no-peer 102% (evidence/task-347/RESULTS.md, 2026-12-16): ~28-40 narinfos per cold burst are paths the peer's store contains (shared system deps); the race correctly gives the peer a chance, the CDN wins, and the daemon relays the 200 (+50 ms vs direct, ~250-330 ms per burst ~ 1%). Relaying the narinfo as a 302 to the upstream file makes Nix fetch it directly (Nix follows narinfo redirects - verify; the NAR is already absolute-URL via TASK-390). Expected: cold none ~102 -> ~101%. Cost: a redirect hop on every race-won narinfo + losing the daemon's byte-observation on those. Marginal - owner decision whether the peer chance is worth 1%.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Nix follows a narinfo 302 (VM test)
- [ ] #2 Paired cold none improves ~1% or the change is reverted
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
MEASURED AND FALSIFIED at d261b19: the 302 handoff makes cold none 103% (was 102%) - Nix re-fetches every 302'd narinfo from the upstream (count rose ~190 -> ~245), a serial extra round trip per race-won path, where the daemon's relay fetched in parallel inside the race. Reverted (76e06a7). The shared-deps relay is the floor for taking peer chances; the PRD exception stands.
<!-- SECTION:FINAL_SUMMARY:END -->
