---
id: TASK-560
title: Reuse a Zstd compression context across authenticated NAR leaves
status: In Progress
assignee: []
created_date: '2026-12-22T14:51:00Z'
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
- [ ] #1 Demonstrate repeated setup in CI first and verify a single encoder for multi-leaf Zstd and zero for LZ4 and raw. Preserve independent frames, bounds, signature checks and backpressure.
- [ ] #2 Compare authenticated throughput, CPU and bytes against the original encoder on the locked NAR closure. Retain negative results.
<!-- AC:END -->
