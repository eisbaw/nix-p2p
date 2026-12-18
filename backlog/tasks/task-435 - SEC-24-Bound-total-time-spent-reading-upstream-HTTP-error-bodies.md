---
id: TASK-435
title: SEC-24 Bound total time spent reading upstream HTTP error bodies
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T03:45:00Z'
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
- [x] #1 Before any fix, re-confirm SEC-24 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Use a controlled clock and a 404 with one byte arriving just before each idle deadline. Require bounded total completion and preserve status and framing for normal and oversized responses.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 55c6362 in GitLab pipeline 1334. Run just cargo-test and inspect security_sec24. The regression failed before production changes in job 20355.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. The controlled error body test verified a single total deadline.
<!-- SECTION:NOTES:END -->
