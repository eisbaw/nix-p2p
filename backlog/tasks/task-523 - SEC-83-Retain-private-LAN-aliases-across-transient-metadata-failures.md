---
id: TASK-523
title: SEC-83 Retain private LAN aliases across transient metadata failures
status: Done
assignee: []
created_date: '2026-12-18T17:56:00Z'
updated_date: '2026-12-18T19:19:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Renewal and cached answers mistake stat errors for garbage collection. TASK-520 handles persisted startup queries only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Reproduce transient errors, preserve registration and private classification, fail the lookup safely and verify recovery and genuine removal.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 50e5098. Alias reconciliation uses exists and cached_answer removes a signed entry on any stat error.

GitLab 31049 at 8f89401. Both transient errors lost state as predicted.

GitLab 31084 on 0b639af. Cached answers, registration and sibling recovery tests passed. All 121 jobs of pipeline 1427 passed including paired tournament 31167.
<!-- SECTION:NOTES:END -->
