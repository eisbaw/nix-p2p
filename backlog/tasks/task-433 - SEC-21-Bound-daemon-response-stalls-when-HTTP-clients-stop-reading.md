---
id: TASK-433
title: SEC-21 Bound daemon response stalls when HTTP clients stop reading
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T08:56:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. daemon-core/src/server.rs bounds request headers. A client that keeps a large response open without reading can hold a connection and block the decoder in daemon-core/src/raw_fallback.rs SkippingSink. Related TASK-372, TASK-384 and TASK-306 cover headers, disconnects and testproxy.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm SEC-21 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Exercise multiple connected nonreaders. Verify bounded write stalls release HTTP slots and decoder workers, unrelated requests complete, and a progressing slow reader can finish.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec21. The regression failed before production changes in job 20355.

GitLab 1368 cargo-test 24095 on 9d3a505 passed. Concurrent open nonreaders released supervised slots while fast and slowly advancing readers completed. The hang-up tests verified input task and decoder release.
<!-- SECTION:NOTES:END -->
