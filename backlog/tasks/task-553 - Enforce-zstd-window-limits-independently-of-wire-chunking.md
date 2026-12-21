---
id: TASK-553
title: Enforce zstd window limits independently of wire chunking
status: Done
assignee: []
created_date: '2026-12-21T18:36:00Z'
updated_date: '2026-12-21T20:36:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm on current HEAD before fixing. Master 219d6ff9 job 43713 failed zstd_bounded_decode on input 6OsDKLUv/UCpAAEAAAADEAAc. The frame declares an oversized window and succeeds in one piece but fails in chunks.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Reject the saved input for every chunk size and enforce configured window limits
- [x] #2 Pass regression and existing fuzz and end-to-end gates in GitLab
- [x] #3 An empty push cannot reopen a complete frame or bypass streaming window enforcement
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Job 43811 confirms the saved regression on 5c440a06. Review found a second route into single-pass mode through an empty push after completion.

Reconfirmed in 43713 and 43811 on the original code. Job 43938 passed the oversized-window case and reproduced the empty-push boundary loss. At b51997c0 pipeline 1829 passed all 122 automated jobs including cargo-test 44065 and zstd_bounded_decode 44096. Streaming header processing keeps the configured window check active. Empty chunks preserve frame completion. Tests distinguish early window rejection from output-cap rejection. No signature bypass or memory exhaustion demonstrated.
<!-- SECTION:NOTES:END -->
