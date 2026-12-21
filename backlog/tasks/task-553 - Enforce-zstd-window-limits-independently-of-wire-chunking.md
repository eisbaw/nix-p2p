---
id: TASK-553
title: Enforce zstd window limits independently of wire chunking
status: In Progress
assignee: []
created_date: '2026-12-21T18:36:00Z'
updated_date: '2026-12-21T18:42:00Z'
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
- [ ] #1 Reject the saved input for every chunk size and enforce configured window limits
- [ ] #2 Pass regression and existing fuzz and end-to-end gates in GitLab
- [ ] #3 An empty push cannot reopen a complete frame or bypass streaming window enforcement
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Job 43811 confirms the saved regression on 5c440a06. Review found a second route into single-pass mode through an empty push after completion.
<!-- SECTION:NOTES:END -->
