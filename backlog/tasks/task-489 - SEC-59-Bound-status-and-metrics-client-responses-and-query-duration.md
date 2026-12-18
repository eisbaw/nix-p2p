---
id: TASK-489
title: SEC-59 Bound status and metrics client responses and query duration
status: In Progress
assignee: []
created_date: '2026-12-18T09:30:00Z'
updated_date: '2026-12-18T09:31:00Z'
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
- [ ] #2 If confirmed, fix with a failing regression first. Verify size rejection before EOF, absolute timeouts with slow data, healthy status and metrics and error handling.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD e62098b before fixing. admin_get reads to EOF without byte or time limits. MR !24 sends oversized and dripping responses.
<!-- SECTION:NOTES:END -->
