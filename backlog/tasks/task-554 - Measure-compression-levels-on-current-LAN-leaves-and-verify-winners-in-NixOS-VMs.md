---
id: TASK-554
title: >-
  Measure compression levels on current LAN leaves and verify winners in NixOS
  VMs
status: Done
assignee: []
created_date: '2026-12-22T00:31:00Z'
updated_date: '2026-12-22T02:57:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm v0.2.0 and current HEAD. TASK-269 modeled whole NAR compression and TASK-270 targeted WAN negotiation. Benchmark the actual LAN /nar/4 independent leaf codecs and levels. GitLab only. Preserve wire compatibility, signature authority and resource bounds.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Red-first tests for sweep correctness and exact round trips including final short leaves
- [x] #2 Compare raw, current LZ4 and zstd levels on identical real NARs with encode and decode CPU, wall time and byte counts in GitLab
- [x] #3 Validate candidates against v0.2.0 using equivalent cold, warm and restarted NixOS VM runs with CPU, fallback and time results
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Red 45027 showed requested LZ4 FAST(1) yielded FAST(4) output. Green 45155 and 45180 at e4df1359. The 288 locked NARs (1073555312 B) each round-tripped across 19 settings three times. Median CPU seconds encode/decode and MB with proofs were raw 1.63/1.52 1075, LZ4-1 4.12/1.98 546, default LZ4-4 3.61/1.93 587, LZ4-32 2.42/1.84 778 and zstd level 1 6.50/3.55 433. LZ4 HC and higher zstd levels cost over 19 s to encode at HC3 and over 17 s at zstd 5. VM validator rejected missing peer byte totals in job 43337. VM comparison 45385 passed with supplier byte logging. Warm full/restarted median ms were release 12041/12066, FAST(32) 15119/13858, raw 17575/16746, zstd 1 12278/12488. Keep current production defaults pending reverse-order check including FAST(1).

Reverse-order GitLab VM job 45528 at f5a96c29 passed. Warm full/restarted median ms and upstream NAR MB respectively: release 12855/12106 and 5.38/2.35, FAST(1) 11712/11397 and 1.38/12.46, FAST(32) 14806/18309 and 30.06/32.42, raw 16703/15974 and 38.61/63.44, zstd 1 11096/12697 and 16.11/2.16. FAST(1) restarted warm used 15.4 vs 13.3 supplier CPU seconds, and all three samples made 29-30 upstream requests vs 0-5. Its full cold median was 15775 vs 14358 ms. Zstd 1 reduced completed peer exchange bytes but used 18.3 vs 13.3 supplier CPU seconds after restart and showed mixed time results across runs. Keep FAST(4). Reproduce with just lan-codec-sweep and just vm-lan-codecs. Measurements include fallback and runner load. Each reported quantity is a separate median.
<!-- SECTION:NOTES:END -->
