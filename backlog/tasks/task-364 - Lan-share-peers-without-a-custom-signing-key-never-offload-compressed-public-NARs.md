---
id: TASK-364
title: >-
  Lan-share peers without a custom signing key never offload compressed public
  NARs
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-21T17:13:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #4). daemon-libp2p/src/main.rs:1646-1716, fabric-libp2p/src/fabric.rs:518-531, daemon-core/src/peer_source.rs:255-271, 547-551: the holdings publisher exists only when lan_metadata (custom signing key) is configured, so a plain lan-share peer pushes no holdings; the consumer gets Some(empty) from listed_holders and the raw decision returns false without kad. Compressed public NARs then go upstream although a LAN peer holds them. The cross-host e2e uses S7_TARGET=lib, compression none, so it misses this. Overlaps TASK-354 (consume-only peers cannot announce).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Unknown holdings (peer never pushed) are distinguished from known absence
- [x] #2 e2e: xz/zstd public path, custom signing off, served by the LAN peer with zero origin NAR bytes
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Related: TASK-354 (lone provider with consume-only peers cannot announce).

Related TASK-387 (2026-12-15): unknown-vs-absent fixed on the NAR fetch path and for a starting publisher; the raw-serve decision (listed_holders treating a never-pushed peer as not holding) is unchanged, so this task's compressed-offload gap remains.

2026-12-16 verification (no code change): STILL REPRODUCES. 4eea95b widened what lan_metadata peers push but the publisher gate is untouched (daemon-libp2p/src/main.rs ~1749: HoldingsSource built only from lan_metadata; a plain lan-share peer runs run_lan_holdings(None) - receive-only). The fix is bigger than 'push store holdings': may_hold_nar consults only the admitted-NAR set (admission needs the signing key), and a plain peer has no serve leg (AvailabilityIndex/CatalogNarSupplier are key-gated) - pushing positive holdings without a serve leg would advertise unreachable NARs. Also found doc drift: listed_holders doc claims never-pushed => None but code returns Some(empty). Left open, re-scoped: plain peers need an admission+serve path that does not require the custom key before any push.

Reopened on 4495ff1c. Reconfirm current HEAD before fixing. GitLab 42494 and 42515 reproduce zero peer serves for the full keyless store with direct downloads or after restart. Extend shared admission without creating signing authority.

GitLab 42925 reproduced 182 upstream fetches with a full keyless peer. At 3c8eea25 the existing unknown versus absent routing distinction remains. Job 43322 passed all six checks including the zstd metadata proxy and zero origin NAR bytes. The larger VM workload can still fall back per NAR.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Done at d8fc5f2. AC#1: unknown-vs-absent fixed at the seam (known_holders None for a never-pusher) AND the raw-serve decision now requires PUSHED holdings - never a kad walk. The 364 first draft's kad-for-unknown change was measured by the lab gate to reintroduce the TASK-335 5s regression (unreachable realise 5.7s vs 0.7s direct: the narinfo answer waits out the kad walk's full budget when the walk queries a just-frozen kad-server peer) - reverted with the pin documented in the code and 3 regression tests. Core landed: a plain lan-share peer (no signing key) publishes its full store index + availability-index NAR fingerprints (StoreBackedHoldings, gated on having a store to serve, custom set always empty) and serves public store NARs. AC#2: e2e libp2p-lan-share-store-serve-compressed (compression ON, signing OFF) proves zero origin NAR bytes with byte-identity; 4 integration tests re-wired to push over the LAN exchange. Lab gate PASSES on the merged state: full warm 95 vs direct 343, control 649/696, unreachable 698/696 (regression gone), healthy 493/696. 92 suites, 1353 tests, 0 failed.
<!-- SECTION:FINAL_SUMMARY:END -->
