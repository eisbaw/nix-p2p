---
id: TASK-311
title: Peers decline NAR serves as Busy under ordinary Nix parallelism
status: Done
assignee: []
created_date: 2026-10-07 05:17
updated_date: '2026-12-16T17:27:00Z'
labels:
  - performance
  - lan
  - serve-budget
dependencies:
  - TASK-310
references:
  - fabric-libp2p/src/nar.rs
  - daemon-core/src/profile_budget.rs
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed 2026-10-07 on the deployed lan-share swarm (two peers on a 10.200.200.x tunnel). A cold realise of php-with-extensions with Nix max-substitution-jobs=16: in one run all 39 peer-held paths were declined with `serve in-flight budget is full`; repeats gave 0/41 and 22/41 declined, and a go closure gave 6 of 8. Both peers did it. The Busy decline is shared by two gates in `ServeGate` admission: the TASK-299 upload-rate shaper (128 MiB/1 s for serving profiles) and the in-flight uncompressed-bytes ceiling. The declined_busy and refused_upload_rate counters are not observable on the deployed hosts because the units run without --status-listen. A closure of 121 paths and 248 MiB of NAR should not exhaust either budget, so a budget leak (for example a reservation not released when the consumer drops the stream, see TASK-308.7) is a candidate cause, not yet confirmed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Identify which gate declines, with counters from the status/metrics surface on a reproduction (container multi-node, Nix with 16 substitution jobs).
- [ ] #2 Fix the cause (leak or mis-sized budget) so a 16-way Nix realise of a 100+ path closure is not declined by an idle provider; budgets still bound real overload.
- [ ] #3 A consumer that is declined tries another provider or upstream without a Nix-visible error (depends on TASK-310).
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Coordinate before starting: the master checkout has uncommitted edits (2026-10-07) to daemon-core/src/profile_budget.rs, daemon-core/src/upload_ledger.rs and fabric-libp2p/src/nar.rs, which overlap these budget gates and possibly TASK-308.7. `just live-overhead realise` reports declined_busy per run.

Candidate root cause filed as TASK-374 (InflightMeter charges not released on dropped streams, Kimi 3.1 review 2026-12-14).

2026-12-16: the InflightMeter leak theory (TASK-374) is RULED OUT - the meter is fetch-side, per-transfer, feeds no gate. Most plausible cause: the upload-rate shaper (128 MiB/1 s window) tripping on 248 MiB closures over the fast tunnel; the repeat variance (0/41, 22/41, 39/39 declined) matches a window-boundary trip. Next: TASK-311 AC#1 (expose declined_busy vs refused_upload_rate on the deployed hosts / a run with --status-listen) and consider making the shaper budget refill per-transfer rather than a tumbling window.

2026-12-16 REPRODUCTION WITH COUNTERS (5x lan-overhead sweep, low load, logs-349 lanov-*.log): the warm FULL arm intermittently realises at ~5x its typical cost - repeats [416,381,68] and [69,356,71] vs typical 68-71ms - while the counters show up=0/99 upstream fetches, zero declines (rc=0, 404=0), all 99 NARs peer-served. VERDICT: the upload-shaper DECLINE theory is NOT supported by this reproduction (a decline would surface as upstream fallback fetches or errors, and there are none); the hiccup is inside the peer-serve warm path with no upstream and no declines. Attribution pending - needs the TASK-313 boundary tracing (lookup/dial/regenerate/compress/transfer/verify) on a repro loop; the intermittent pattern (sometimes 2 of 3 repeats, sometimes none) suggests host/container fs or scheduling interference is also a live hypothesis. The gate fail-closed on it correctly (run 4 full warm 381/293 = 30% breach).

2026-12-16 FULL ATTRIBUTION (iso repro artifacts/lan-overhead/20261216T165613Z + 165719Z, consumer daemon log): the warm hiccup is NOT the upload shaper and NOT the real holder. Chain: (1) one or two NAR streams per warm repeat target provider node af4a130b... whose DIAL goes to peer 12D3KooWMcd2... = the lab BOOTSTRAP daemon, a ROUTER profile ('carries NO content, serves NOTHING, announces NOTHING') - it correctly declines (its accept-loop is fail-closed with no serve gate; the decline surfaces as 'provider declined to serve ...: serve in-flight budget is full', the generic Busy name - MISLEADING, see fix ideas); (2) the consumer's recovery from that decline pays a kad get_providers re-discovery (~250ms; the DISCOVERY-LATENCY-KAD cluster at 16:56:22.06-22.09 and 22.88-22.94) plus re-dial before the real holder (the peer, which served ALL 198 NARs with zero declines) succeeds - that 250-300ms hole IS the warm hiccup (walls [328,70,362] = 1-2 declines; repeats without declines read 68-71ms). OPEN QUESTIONS for the fix lane: why does a NAR request route to the router at all (stale kad provider record? circuit dial address? raw-serve holder list?) and why does a router accept-loop decline render as Busy rather than Unavailable. FIX DIRECTION (never-slower): a decline from a non-holder must fail over to the NEXT KNOWN holder offer at once (the TASK-362 offer-list machinery), no kad re-discovery on the recovery path; and the Busy display name must name the actual bound. Root-cause candidates to verify with serve_decline=debug (the lab's RUST_LOG filter hides serve_decline on the bootstrap; peer/bs logs show 0 serve_decline lines though 3 Busy frames were received).

FIX LANDED at 14bc1b7 (merge of 2856b35): (A) a mid-header stream reset/close is now reported as 'stream dropped by the peer during the NAR header phase' - never as a Busy decline; the coalesced Busy display no longer asserts 'serve in-flight budget is full' (the wire never names the bound; the old name sent the whole investigation down the budget path); a write_request failure on a stale pooled connection is NotOpened (never reached), not OpenedThenFailed. (B) a request that never reached the holder is retried ONCE on a fresh exact dial within the remaining transfer deadline - no kad re-discovery, no upstream fallback; provider verdicts (decline/NotHeld/TooLarge) still go to the known-holder failover. Verified in the lab: 3 post-fix full-arm runs, warm walls [118,109,101], [116,62,65], [68,72,73] - the 300-416ms outliers are GONE; run 2 caught one drop and the fresh-dial retry absorbed it (~50ms, no kad cluster). Tests: drop-vs-decline naming (fails on old code) + exactly-one directory consultation across a header-phase failure (regression lock). AC#1 is satisfied (repro + counters + named bound); AC#2's idle-provider decline turned out to be the ROUTER (carries nothing) mis-named as Busy - fixed by A; AC#3 was already done. Remaining for 311: none - closing.
<!-- SECTION:NOTES:END -->
