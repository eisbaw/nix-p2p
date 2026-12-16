---
id: TASK-334
title: Daemon-side NAR fallback and hedged upstream fetch for raw-rewritten narinfos
status: Done
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-16T18:36:00Z'
labels:
  - performance
  - lan-share
  - reliability
dependencies:
  - TASK-332
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Supersedes the mechanism of TASK-310. When a narinfo was rewritten to raw and the peer then declines, is unreachable or truncates, Nix sees a 404 and retries the next substituter (9 404s in the healthy arm). Instead the daemon falls back itself: fetch the compressed NAR from upstream and decompress it on the fly to the raw bytes Nix expects. Hedge: if the peer has not delivered the first byte within a few RTTs, start the upstream fetch in parallel and use whichever verifies first.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 No Nix-visible 404 caused by a peer failure in the healthy, busy and unreachable arms
- [ ] #2 Hash verification unchanged: the served raw NAR still matches the signed NarHash
- [ ] #3 Hedge delay is RTT-derived, not a fixed constant
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-14: fallback half implemented on branch task-353 (raw_fallback.rs): peer bounded (1 s headers, 1 s body idle) then upstream decompressed at the same offset. Not yet: RTT-derived hedge delay (AC#3) - the bounds are fixed constants.

TASK-353 (8a02934) landed the fallback and a hedge at a FIXED 1 s header bound (RAW_PEER_HEADERS_WITHIN). AC#1/#2 largely met by it; AC#3 (RTT-derived hedge delay) still open.

AC#3 remains open (RTT-derived hedge bound; the lan_min_rtt seam lives one crate away from raw_fallback.rs and the pinned 1s tests need updating with explicit RTT fixtures) - recommend a dedicated lane; ACs #1/#2 remain satisfied as verified in the 2026-12-16 sweep.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Done at 3fd4ba8 (merge of 0304d09). AC#3: the raw-NAR hedge header bound is now clamp(4 x slowest measured holder RTT, 250ms, 2s) via the existing PeerFabric::peer_rtt seam threaded as a HedgeRtt closure - the same closure-over-fabric pattern as UsableHolders/KnownCustom; k=4 mirrors the narinfo head-start rule (one rule shape); unmeasured keeps the 1s default; BODY_IDLE stays constant (stall detector, not a race bound); down-holder immediate hedge untouched. All 3 ACs now satisfied (AC#1/#2 verified in the 2026-12-16 sweep, AC#3 landed here). Bite: 3 new RTT tests fail with the derivation pinned back to constant 1s.
<!-- SECTION:FINAL_SUMMARY:END -->
