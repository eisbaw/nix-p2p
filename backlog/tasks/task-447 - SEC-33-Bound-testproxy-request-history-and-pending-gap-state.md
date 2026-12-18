---
id: TASK-447
title: SEC-33 Bound testproxy request history and pending gap state
status: In Progress
assignee: []
created_date: '2026-12-17T23:02:00Z'
updated_date: '2026-12-18T02:59:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. testproxy/src/record.rs and proxy.rs retain full paths and unmatched timestamps until reset.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-33 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Send long unique misses without reset. Assert bounded retained bytes, reported overflow and accurate counters.
- [x] #3 Re-confirm SEC-33 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #4 If confirmed, fix with a failing regression first. Block a large export. Reject overlapping exports quickly, keep stats responsive and restore export after release.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 9ba5837. Run just cargo-test and inspect sec33. All new regression cases failed in GitLab pipeline 1337 job 20665 before remediation.

SEC-33 review at 99f5d25. Limit simultaneous full request log exports. testproxy admin serializes a separate full log for every stalled GET. Concurrent slow readers can retain gigabytes even with the history cap.

Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Second full log was serialized while the first writer stalled.
<!-- SECTION:NOTES:END -->
