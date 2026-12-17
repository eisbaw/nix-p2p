---
id: TASK-333
title: 'Take kad off the lan-share narinfo path: will_serve_raw from a local LAN index'
status: Done
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-17T01:01:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-332
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
will_serve_raw runs a kad find_providers walk before every narinfo response, including disk-cache hits; with a frozen LAN peer it waits out the 5 s discovery deadline (warm p50 5002 ms, TASK-309 notes). For lan-share, answer the raw-serve decision from a local in-memory index of which known LAN peers hold a NarHash (fed by LAN announcements / the holdings exchange), with no network round trip on the narinfo path. Public-share kad behaviour is unchanged.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 On lan-share, will_serve_raw makes no kad query and adds < 1 ms p50
- [ ] #2 Unreachable-peer arm: narinfo p50 within the gate margin of direct
- [ ] #3 Healthy-peer arm still gets peer-served NARs
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Partial: MemoRawServe (30 s yes / 2 s no, single-flight) removes repeat kad lookups; a frozen LAN peer still costs the 5 s discovery deadline on the first lookup per NarHash. A 1 s LAN kad substream timeout was tried and reverted (2347701/753efa2): it cut busy healthy peers off (full-arm narinfo p50 2.5 s).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Verified and closed at a02a1eb. AC#1: PeerFabricRawServe::will_serve_raw_sized answers from pushed LAN holdings only (never a kad walk, TASK-335 pin restored in d8fc5f2; 124-319ns memory probe). AC#2: just lan-overhead PASSES all 4 arms on 55d979e (unreachable@0 narinfo p50 2ms vs 117ms direct, cold realise 691 vs 697ms). AC#3: healthy/full arms serve peer NARs (full@0 99/99 peer NARs, 265 vs 697ms cold, 112 vs 318ms warm; mpv VM tournament full arm 59/48% of direct).
<!-- SECTION:FINAL_SUMMARY:END -->
