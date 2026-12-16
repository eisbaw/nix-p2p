---
id: TASK-396
title: 'Trusted-absence narinfo delegation: 404 when no holder CAN hold the path'
status: To Do
assignee: []
created_date: '2026-12-16T01:41:00Z'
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
- [ ] #1 A path proven absent (trustworthy signal) is 404d at once; Nix's whole path then goes through the direct upstream substituter
- [ ] #2 The holdings-lag custom case still recovers (e2e libp2p-lan-custom-build 37/37)
- [ ] #3 Paired cold mpv none at or below 100% of direct
<!-- AC:END -->
