---
id: TASK-500
title: PERF-47 Skip announce-after-fetch reservations on NAR HEAD requests
status: Done
assignee: []
created_date: '2026-12-18T12:24:00Z'
updated_date: '2026-12-18T12:48:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Correlated NAR HEAD success or redirect can consume announce slots for a minute without any download. Check TASK-77 and TASK-430 for context.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD before fixing
- [x] #2 Prove HEAD 200 and 302 skip the hook and GET retains it with red-green request tests
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 2b85ed1 in daemon-core/src/server.rs success hook without method check.

Red at cf2cdd3 in GitLab cargo-test 28539. HEAD fired once per response for both 200 and 302. GET controls fired once each.

Fixed at 44c8f7d. GitLab cargo-test 28782 on e504a1e passed the HEAD and GET 200/302 hook matrix. The combined job includes separate intentionally failing regressions for the next round.
<!-- SECTION:NOTES:END -->
