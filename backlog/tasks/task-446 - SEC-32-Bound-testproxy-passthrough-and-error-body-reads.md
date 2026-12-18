---
id: TASK-446
title: SEC-32 Bound testproxy passthrough and error body reads
status: Done
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. testproxy/src/proxy.rs serve_passthrough and forward_status use unbounded reads and lose status or errors.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-32 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Test oversized, truncated and dripping bodies, preserving valid error statuses.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec32. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Oversize, incomplete, stalled and well-formed response controls passed.
<!-- SECTION:NOTES:END -->
