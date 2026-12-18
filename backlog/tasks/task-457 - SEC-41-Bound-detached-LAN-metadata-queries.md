---
id: TASK-457
title: SEC-41 Bound detached LAN metadata queries
status: To Do
assignee: []
created_date: '2026-12-18T00:48:00Z'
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
- [ ] #1 Re-confirm SEC-41 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Exercise a burst of distinct keys with delayed responders, check a hard in-flight limit, fail closed for private paths and recover permits on completion or timeout.
<!-- AC:END -->
