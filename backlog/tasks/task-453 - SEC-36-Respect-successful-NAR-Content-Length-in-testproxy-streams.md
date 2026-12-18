---
id: TASK-453
title: SEC-36 Respect successful NAR Content-Length in testproxy streams
status: In Progress
assignee: []
created_date: '2026-12-17T23:33:00Z'
updated_date: '2026-12-18T00:16:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. testproxy/src/http.rs and proxy.rs stream successful NARs to EOF, even after the declared length. TASK-446 covers buffered errors and passthrough.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-36 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Return a one-byte NAR with excess data and keep the socket open. Require prompt completion at the declared length, correct cache contents and no commit on truncation.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The sec36 regression failed in job 21015.
<!-- SECTION:NOTES:END -->
