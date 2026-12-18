---
id: TASK-517
title: Diagnose intermittent LAN holdings push failure in production_path_through_run
status: In Progress
assignee: []
created_date: '2026-12-18T16:15:00Z'
updated_date: '2026-12-18T16:17:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
GitLab 29955 at 69996c3 failed line 411 before the Kademlia lookup. TASK-499 concerns a different test and later discovery step.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Reproduce with deterministic ordering or collect evidence for a targeted fix without weakening either holdings expectation
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 69996c3. A one-item stream listener drops a second simultaneous holdings push before the consumer polls. Both failed sends and successful keepalives recur at 10 seconds. This is a plausible cause of job 29955, but its original log does not identify which push was missing.
<!-- SECTION:NOTES:END -->
