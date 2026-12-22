---
id: TASK-557
title: Send authenticated Bao parents with each compressed LAN leaf
status: Done
assignee: []
created_date: '2026-12-22T06:34:00Z'
updated_date: '2026-12-22T10:53:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm current HEAD first. TASK-514 coalesced raw sender writes only. TASK-526 concerns the receiver. The default LZ4 and zstd branches of encode_validated still perform separate blocking sender round trips for each 64-byte parent. Preserve wire compatibility, validation, bounded memory and socket backpressure.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Demonstrate extra sender handoffs before changes and verify one per compressed leaf with byte-identical streams and exact accounting across uneven geometry
- [x] #2 Run GitLab CI, backpressure and integrity tests, and paired VM timings against the same code without coalescing. Reject meaningful regressions.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Rejected after measurement. GitLab !75 closed without merge. Commit 0541cf9e exposed 129 versus 65 writes in job 46780. Candidate c0e7a247 passed job 46918 and the full CI pipeline. Same codec, paired against 6d3fd890. Medians of three trials in ms, full cold/warm then restarted cold/warm. Job 47012 under heavy load: 20176/21061/21514/16665 baseline, 22010/22752/15946/12826 candidate. Job 47729: 14511/12860/14668/14615 baseline, 15171/16555/17126/15847 candidate. Full warm median upstream GETs rose from 4 to 19 on repeat. Fewer sender writes did not produce a repeatable speedup. Retained both raw GitLab artifacts without expiry. Recheck current HEAD and control for fallback before revisiting.
<!-- SECTION:NOTES:END -->
