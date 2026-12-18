---
id: TASK-464
title: SEC-45 Stop local provider advertisements on failed withdrawals
status: To Do
assignee: []
created_date: '2026-12-18T02:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 99f5d25. Re-confirm against current HEAD before fixing. announcer.rs only calls stop_providing after tombstone quorum. A failed LAN eviction withdrawal can advertise dead content indefinitely and fill all local slots.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-45 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Withdraw with quorum unavailable. Verify local provider removed, durable tombstone and error preserved, and a later re-admission survives.
<!-- AC:END -->
