---
id: TASK-514
title: PERF-51 Coalesce Bao parent proofs with their following raw LAN leaf
status: Done
assignee: []
created_date: '2026-12-18T14:22:00Z'
updated_date: '2026-12-18T18:03:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Warm full LAN optimization. TASK-197 covers protocol correctness. Each tiny parent makes a separate worker and socket round trip.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Retain byte-identical Bao framing and bounded backpressure, count handoffs and compare paired warm VM timings
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at b491117. Each raw 64-byte parent proof triggers a separate worker handoff.

Red at bcf3428 in GitLab workspace tests 29512. 129 handoffs for 65 raw leaves.

GitLab 29747 at 7812125 passed the 65-handoff regression, canonical output and backpressure checks. Paired VM job 29830 measures the combined effect.

Paired VM job 29830. Full warm slowed from 14869 to 22943 ms, with 18 raw peer serves and 164 origin NARs. The handoff reduction is verified but does not establish an install speedup. Re-test with PERF-53 and PERF-54.

GitLab 1419 passed 121 jobs at 5842914. Paired job 30195 full warm medians 14223 ms vs 18307 before and 22897 direct. Median run 121 raw serves, zero zstd, 61 origin. Cold full 25787 vs 23651 direct. Combined results vary and do not isolate this change.
<!-- SECTION:NOTES:END -->
