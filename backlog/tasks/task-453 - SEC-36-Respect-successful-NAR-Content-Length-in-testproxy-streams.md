---
id: TASK-453
title: SEC-36 Respect successful NAR Content-Length in testproxy streams
status: Done
assignee: []
created_date: '2026-12-17T23:33:00Z'
updated_date: '2026-12-18T05:28:00Z'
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
- [x] #2 If confirmed, fix with a failing regression first. Return a one-byte NAR with excess data and keep the socket open. Require prompt completion at the declared length, correct cache contents and no commit on truncation.
- [x] #3 Re-confirm SEC-36 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Exercise complete and truncated responses and close-delimited controls, preserving the byte cap and absolute deadline.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The sec36 regression failed in job 21015.

SEC-36 review at 2491e75. Respect Content-Length on buffered testproxy responses. Buffered responses still wait for EOF after a complete Content-Length on metadata, errors and passthrough. An open socket can tie up a worker and yield 502.

Reconfirmed at HEAD f530f15 before fixing. GitLab 1358 job 22963. All three buffered response paths timed out waiting for origin EOF.

GitLab pipeline 1359 passed all 114 scheduled jobs on e77163e, including cargo-test 23080. NAR and buffered framing and truncation controls passed.
<!-- SECTION:NOTES:END -->
