---
id: TASK-560
title: Reuse a Zstd compression context across authenticated NAR leaves
status: Done
assignee: []
created_date: '2026-12-22T14:51:00Z'
updated_date: '2026-12-22T21:42:00Z'
labels: []
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on HEAD. The authenticated sender constructs a Zstd encoder and 128 KiB scratch per 64 KiB leaf. Zstd 1 showed lower wire bytes but more supplier CPU in five VM comparisons. TASK-203 covered streaming. This is reuse within a single response, with independent frames and no policy change.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Demonstrate repeated setup in CI first and verify a single encoder for multi-leaf Zstd and zero for LZ4 and raw. Preserve independent frames, bounds, signature checks and backpressure.
- [x] #2 Compare authenticated throughput, CPU and bytes against the original encoder on the locked NAR closure. Retain negative results.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
GitLab 48676 red (five contexts for five leaves), 48948 green. Jobs 48698/48970: identical lengths across 16,416 authenticated round trips. Cross-job CPU results inconclusive, including unchanged LZ4 and raw controls. Job 49103 alternated order on the same 288 NARs for four trials per level and compared every length-prefixed frame byte-for-byte. Median per-trial frame encode CPU savings 5.33% at Zstd 1 and 6.47% at Zstd 3, with lower wall time in all eight trials. This excludes Bao and networking. Kept raw job artifacts and paired timings in the job trace.

Merged !79 at b44b8aa9. Zstd 1 VM jobs 49310 and 49324 preserved. Repeat full warm 15672 to 11256 ms and restarted warm 13023 to 11079 ms with five upstream GETs for both restarted arms. VM order, load and fallback confound the magnitude. Trust the paired encoder timings for isolated gains. Kept LZ4 FAST(4) on the LAN because existing suppliers choose Zstd 3 for a Zstd request and the sweep patched both endpoints. No default-policy change.
<!-- SECTION:NOTES:END -->
