---
id: TASK-554
title: >-
  Measure compression levels on current LAN leaves and verify winners in NixOS
  VMs
status: In Progress
assignee: []
created_date: '2026-12-22T00:31:00Z'
updated_date: '2026-12-22T01:56:00Z'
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
- [ ] #3 Validate candidates against v0.2.0 using equivalent cold, warm and restarted NixOS VM runs with CPU, fallback and time results
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Red 45027 showed requested LZ4 FAST(1) yielded FAST(4) output. Green 45155 and 45180 at e4df1359. The 288 locked NARs (1073555312 B) each round-tripped across 19 settings three times. Median CPU seconds encode/decode and MB with proofs were raw 1.63/1.52 1075, LZ4-1 4.12/1.98 546, default LZ4-4 3.61/1.93 587, LZ4-32 2.42/1.84 778 and zstd level 1 6.50/3.55 433. LZ4 HC and higher zstd levels cost over 19 s to encode at HC3 and over 17 s at zstd 5. VM validator rejected missing peer byte totals in job 43337. VM comparison 45385 passed with supplier byte logging. Warm full/restarted median ms were release 12041/12066, FAST(32) 15119/13858, raw 17575/16746, zstd 1 12278/12488. Keep current production defaults pending reverse-order check including FAST(1).
<!-- SECTION:NOTES:END -->
