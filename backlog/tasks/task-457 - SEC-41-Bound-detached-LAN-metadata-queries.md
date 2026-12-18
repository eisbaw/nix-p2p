---
id: TASK-457
title: SEC-41 Bound detached LAN metadata queries
status: Done
assignee: []
created_date: '2026-12-18T00:48:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 098afda. Re-confirm against current HEAD before fixing. lan_metadata.rs fetch_within detaches pending per-request work when callers cancel or delegate early. Peer fanout multiplies outstanding work.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-41 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Exercise a burst of distinct keys with delayed responders, check a hard in-flight limit, fail closed for private paths and recover permits on completion or timeout.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. All 128 pending lookups survived their callers.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. A burst of detached requests respected the shared 64-lookup budget, then admitted fresh work. Private misses stayed LAN-only.
<!-- SECTION:NOTES:END -->
