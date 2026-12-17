---
id: TASK-428
title: SEC-18 Bound idle testproxy connections and request header lifetime
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. testproxy/src/server.rs spawns a thread per connection. Check http.rs parse_request for incomplete headers retaining fixture threads and descriptors indefinitely.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test idle and slow-drip clients. Bound workers and header lifetime, release resources and verify healthy fixture requests recover.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. An incomplete header held a worker past 35 seconds. The child process test passes with the absolute deadline. Verify saturation and slow drip under load.
<!-- SECTION:NOTES:END -->
