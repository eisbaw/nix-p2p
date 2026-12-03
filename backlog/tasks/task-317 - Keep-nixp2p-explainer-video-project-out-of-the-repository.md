---
id: TASK-317
title: Keep nixp2p-explainer video project out of the repository
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-03T19:23:00Z'
labels:
  - hygiene
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Untracked nixp2p-explainer/ (439 MB, near-copy of ~/topics/opus48vid/nixp2p-video) and nixp2p-explainer.prompt.txt sit in the repo root and would be swept in by 'git add -A'. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (all 3).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Both paths are moved out of the repo or ignored, and git status no longer lists them
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Moved nixp2p-explainer/ and nixp2p-explainer.prompt.txt to ~/topics/nixp2p-explainer/ (outside the repo).
<!-- SECTION:FINAL_SUMMARY:END -->
