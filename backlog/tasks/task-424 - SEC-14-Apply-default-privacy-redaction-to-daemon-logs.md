---
id: TASK-424
title: SEC-14 Apply default privacy redaction to daemon logs
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. Compare daemon-core/src/operator.rs PrivacyPolicy with server.rs substitution logging and daemon-libp2p/src/lib.rs announcement failures. Related TASK-120 and TASK-240.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Capture stdout and stderr for successful and failed operations. Verify default logs hide sensitive identifiers and explicit diagnostics retain their warning.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Default success and abort logs exposed the NAR hash. The capture test now passes. Review remaining startup and diagnostic output before closure.
<!-- SECTION:NOTES:END -->
