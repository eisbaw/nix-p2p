---
id: TASK-522
title: SEC-82 Bound cached testproxy metadata reads
status: Done
assignee: []
created_date: '2026-12-18T17:49:00Z'
updated_date: '2026-12-18T18:03:00Z'
labels:
  - security
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
A stale oversized fixture metadata file bypasses the upstream cap on GET and HEAD. TASK-509 covers the production daemon only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Cap actual reads at the upstream metadata limit, allow exact boundary and treat oversized cache entries as misses.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 0f49865. DiskCache read_small reads to EOF without checking the file length.

GitLab 30806 red on 26ff50e. An oversized cached metadata file was returned.

GitLab 31049 at 8f89401. Exact boundary and oversized cache checks passed.
<!-- SECTION:NOTES:END -->
