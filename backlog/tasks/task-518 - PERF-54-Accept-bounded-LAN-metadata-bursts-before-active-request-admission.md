---
id: TASK-518
title: PERF-54 Accept bounded LAN metadata bursts before active request admission
status: Done
assignee: []
created_date: '2026-12-18T16:17:00Z'
updated_date: '2026-12-18T18:03:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Same one-item vendor listener as TASK-517, distinct metadata protocol. A request burst can lose streams before reaching the 25-per-peer metadata gate, causing transport backoff and origin selection. TASK-309 concerns local lookups.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Reproduce with simultaneous metadata streams, preserve authorization and existing 25 per peer and 32 global active limits, compare paired VM results
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 69996c3. The metadata protocol uses the same one-item inbound stream channel as holdings. The application admission gate only runs after delivery.

Red at 7e6952b in GitLab workspace tests 30077. A paused accept loop retained only 1 of 25 metadata opens.

GitLab 30112 passed the 25-stream paused receiver case on 5842914.

GitLab 1419 passed 121 jobs at 5842914. Paired job 30195 full warm medians 14223 ms vs 18307 before and 22897 direct. Median run 121 raw serves, zero zstd, 61 origin. Cold full 25787 vs 23651 direct. Combined results vary and do not isolate this change.
<!-- SECTION:NOTES:END -->
