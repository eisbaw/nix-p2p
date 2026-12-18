---
id: TASK-489
title: SEC-59 Bound status and metrics client responses and query duration
status: Done
assignee: []
created_date: '2026-12-18T09:30:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 145528d. Re-confirm against current HEAD before fixing. The CLI admin_get helper reads unbounded bytes to EOF with no deadline. A replacement listener can exhaust resources. TASK-240 provides the admin feature and SEC-15 protects inbound listeners only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-59 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Verify size rejection before EOF, absolute timeouts with slow data, healthy status and metrics and error handling.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD e62098b before fixing. admin_get reads to EOF without byte or time limits. MR !24 sends oversized and dripping responses.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27358. Status and metrics client response size and request deadline controls passed.
<!-- SECTION:NOTES:END -->
