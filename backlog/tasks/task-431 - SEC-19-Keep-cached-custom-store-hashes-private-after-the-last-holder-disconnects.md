---
id: TASK-431
title: >-
  SEC-19 Keep cached custom store hashes private after the last holder
  disconnects
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs retain drops the last certified custom flag while the raw NAR correlation survives. daemon-libp2p/src/main.rs consults only live holdings before daemon-core/src/raw_fallback.rs fetches upstream metadata. Related TASK-421 and TASK-378 cover mixed peers and slow live holders.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm SEC-19 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Fetch certified custom metadata, disconnect its only holder, then request the raw NAR. Assert zero origin requests on failure and after cache reopen. Preserve public fallback for proven public content.
<!-- AC:END -->
