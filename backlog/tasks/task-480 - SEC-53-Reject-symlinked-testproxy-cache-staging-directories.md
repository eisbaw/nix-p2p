---
id: TASK-480
title: SEC-53 Reject symlinked testproxy cache staging directories
status: Done
assignee: []
created_date: '2026-12-18T08:20:00Z'
updated_date: '2026-12-18T10:00:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 9d3a505. Re-confirm against current HEAD before fixing. DiskCache::new follows a pre-existing root or .tmp symlink and can erase unrelated files during startup cleanup. Pre-planted local cache layout required.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-53 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Test disposable root and staging symlink escapes, preserve sentinel bytes and cleanup of genuine orphans. Check nested paths for similar escapes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 85dc188 before fixing. Source inspection and separate regression checkpoint in pipeline 1370. DiskCache new follows root and staging links during creation and cleanup. CI result pending.

GitLab pipeline 1371 passed all 114 scheduled and two manual jobs on 2474725, including cargo-test 24409. Job 24291 failed all three testproxy symlink cases. Pinned descriptors preserved sentinel files and genuine cleanup.
<!-- SECTION:NOTES:END -->
