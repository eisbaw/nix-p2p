---
id: TASK-396
title: 'Trusted-absence narinfo delegation: 404 when no holder CAN hold the path'
status: In Progress
assignee: []
created_date: '2026-12-16T01:41:00Z'
updated_date: '2026-12-18T12:01:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The last cold no-peer residual (mpv 103-105% of direct, tight rounds): Nix waits 0.1-1.0 s between its last narinfo and its first NAR in the daemon arm (direct: 60 ms) with no requests in flight anywhere - inside Nix's queryMissing bookkeeping with TWO substituters (daemon p10 + upstream p50). Removing the daemon from the narinfo path for proven-absent hashes (404 at once; Nix then handles narinfo+NAR entirely on its direct upstream substituter) closes it. UNSAFE as a simple usable_holders==Some(0) check: holdings lag path admission (the custom-lag case TASK-387 fixed with the skipped-peers retry), and a 404 would also be negative-cached by Nix for 3600 s, losing the LAN hit for a path the peer admits seconds later. Needs a trusted-absence tri-state: candidates empty AND skipped non-empty (every connected peer pushed a holdings set not listing it) is NOT sufficient - that is exactly the lag; the design must add e.g. a holdings generation/freshness signal from the peer (its last full-set push covers its current store scan) or ask the skipped peers once FIRST (bounded, as today) and only then 404. Verify with the custom-lag e2e (libp2p-lan-custom-build) plus the paired mpv tournament (expect none at or below 100%).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A path proven absent (trustworthy signal) is 404d at once; Nix's whole path then goes through the direct upstream substituter
- [x] #2 The holdings-lag custom case still recovers (e2e libp2p-lan-custom-build 37/37)
- [ ] #3 Paired cold mpv none at or below 100% of direct
- [x] #4 Re-confirm PERF-31 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #5 If confirmed, fix with a failing regression first. Simulate shuffled sets larger than the fanout, ensure healthy certified holders are tried before delegation, maintain request and backoff bounds.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Landed e875b6d (5e2cc4d). AC#3 partially: paired cold mpv none 104 -> 102% [102,102,103,102,103] (load 5-7); warm none 99% (Nix's negative cache takes the daemon out of warm entirely). The remaining ~2% cold is Nix's own two-substituter bookkeeping: 182 loopback 404s + its per-path second-substituter fetch and sqlite negative inserts - not reachable from the daemon. Gates: fmt-check, clippy, cargo-test 90 suites 1265 passed 0 failed. Custom-lag semantics preserved (ask the skipped peers once, then 404); frozen peers fall back to the race (never asked); the relay profile (Nix's only substituter) keeps the race - gate is nar_redirect_allowed.

PERF-31 review at 22e3bdb. Check known LAN providers before limiting metadata fanout. The first eight peers can exclude the only certified holder. Using their quiet responses as evidence of absence can delegate a custom path or force a rebuild.

Reconfirmed at HEAD 74ee89a before fixing. MetadataPeers rotates and truncates before holdings filtering. MR !23 installs eight quiet peers and a ninth certified holder in the production connection registry.

GitLab paired NixOS VM job 24175 on 9d3a505 versus 6f34981, median of three with concurrent jobs. Cold no-hit 23992 ms versus 23634 direct (+358 ms), warm 22919 versus 23008. AC3 remains open. Half and full warm 14167 and 18227 ms. This predates the PERF-31 change.

GitLab 1402 cargo-test 28130 at c801f07 passed the certified ninth holder case after job 27357 reproduced false absence. Paired NixOS mpv job 28213, three runs per arm. Cold no-hit 24019 ms versus direct 23922 (+97 ms), warm 23780 versus 23365 (+415 ms). AC3 remains open even though the integer percentage rounds cold to 100. Shared runner load varied.
<!-- SECTION:NOTES:END -->
