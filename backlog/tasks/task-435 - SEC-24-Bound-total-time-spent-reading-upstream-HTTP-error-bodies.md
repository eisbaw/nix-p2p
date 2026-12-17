---
id: TASK-435
title: SEC-24 Bound total time spent reading upstream HTTP error bodies
status: To Do
assignee: []
created_date: '2026-12-17T22:38:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. daemon-core/src/upstream.rs read_error_body restarts its idle timer per frame. A trickling non-200 response can delay fallback despite the 64 KiB cap. TASK-225 covers an idle response.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm SEC-24 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [ ] #2 If confirmed, fix the root cause and add regression coverage. Use a controlled clock and a 404 with one byte arriving just before each idle deadline. Require bounded total completion and preserve status and framing for normal and oversized responses.
<!-- AC:END -->
