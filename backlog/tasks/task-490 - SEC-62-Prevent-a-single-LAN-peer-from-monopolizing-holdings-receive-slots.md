---
id: TASK-490
title: SEC-62 Prevent a single LAN peer from monopolizing holdings receive slots
status: To Do
assignee: []
created_date: '2026-12-18T09:33:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at fe0571e. Re-confirm against current HEAD before fixing. Four partial streams from one peer can occupy every receive permit before a certified push can be read. SEC-60 covers retained state only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-62 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Open concurrent stalled streams and admit a verified producer concurrently. Bound receive work across connections and protocols, preserve release on failure, cancellation and timeout.
<!-- AC:END -->
