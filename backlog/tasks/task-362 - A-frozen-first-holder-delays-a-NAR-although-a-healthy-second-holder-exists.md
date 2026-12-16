---
id: TASK-362
title: A frozen first holder delays a NAR although a healthy second holder exists
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T15:43:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #6, #7). daemon-core/src/peer_source.rs:93-111, 386-415, 443-452; daemon-core/src/discovery.rs:1287-1334. Records/offers are tried serially; the stream-open cancel predicate is holders.iter().any(peer_usable), so a healthy OTHER holder keeps a stalled attempt alive; per-attempt timeouts are not bounded by one request deadline. Also: one peer's raw-size header larger than the signed NarSize returns SourceError::TooLarge for the whole request, skipping honest holders and the upstream.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Stream open is cancelled on the selected peer going unusable, not any holder
- [ ] #2 One pre-commit deadline bounds all peer attempts; failover to the next holder or upstream is staggered within it
- [x] #3 A size header that disagrees with the signed NarSize is a bad offer for that peer only; test: two holders, first lies, second serves
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Landed e3feccf (commit 47ff4b6). AC#1: stream open ends when THE SELECTED provider is down (directory phase keeps any-holder); test a_frozen_selected_holder_fails_over_to_the_live_one_at_once fails on the old predicate (Elapsed at 10 s simulated). AC#3: TooLarge with a signed NarSize is a bad offer for that provider only; without a signed size (local 256 MiB floor) still request-wide (decided via lead: option A, KISS); test a_holder_over_the_signed_nar_size_is_one_bad_offer fails on the old code. AC#2 (one pre-commit deadline over all peer attempts) not done: raw_fallback's 1 s bound + upstream hedge covers the upstream side; a stall that still answers pings waits out its own timeout (TASK-385 trickle). Gates on the branch: fmt-check, clippy, cargo-test 1255 passed 0 failed (one unrelated load-flaky upstream budget timing test passed on rerun).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (4fd5e33): failover from a frozen selected holder; size lie = one bad offer. AC#2 (deployed-host observation) rides TASK-400.
<!-- SECTION:FINAL_SUMMARY:END -->
