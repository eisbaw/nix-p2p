---
id: TASK-560
title: Reuse a Zstd compression context across authenticated NAR leaves
status: In Progress
assignee: []
created_date: '2026-12-22T14:51:00Z'
updated_date: '2026-12-22T17:02:00Z'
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
<!-- SECTION:NOTES:END -->
