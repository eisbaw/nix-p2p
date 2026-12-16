---
id: TASK-367
title: Bandwidth estimate drops the calibration after one small transfer
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T11:37:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #14). peer-fabric/src/transfer_stats.rs:65-99, 247-253: LinkEstimate::peer returns LinkEstimate::of(t) as soon as any transfer summary exists; after a sub-512 KiB transfer bulk_bytes_per_s is None and the calibrated LAN bandwidth vanishes from the public-path decision; the custom min-bandwidth path takes the median of all rates incl. tiny socket-buffered ones. A known-slow link can be chosen for a large NAR.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Latency and bulk bandwidth are combined independently (calibration kept until a qualifying bulk sample exists)
- [x] #2 Test: calibration -> small transfer -> large-path decision still uses the calibrated rate
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 9c7cf6e (commit 56433cc). LinkEstimate::peer splits latency (transfer TTFB) from bandwidth (bulk transfer rate, else Some(0) when most fail, else the calibration); TransferStats::peer_bytes_per_s uses the same bandwidth helper (one rule). Bite: reverted, calibration_survives_a_small_transfer fails (calibrated 1 MB/s vanished after one 64-KiB transfer; a known-slow peer would be selected for a 20 MB NAR). Gates on the merged branch: 91 suites, 1302 passed.
<!-- SECTION:FINAL_SUMMARY:END -->
