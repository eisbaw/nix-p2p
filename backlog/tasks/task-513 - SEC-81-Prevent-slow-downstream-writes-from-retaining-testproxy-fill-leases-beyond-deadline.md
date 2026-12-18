---
id: TASK-513
title: >-
  SEC-81 Prevent slow downstream writes from retaining testproxy fill leases
  beyond deadline
status: Done
assignee: []
created_date: '2026-12-18T14:15:00Z'
updated_date: '2026-12-18T15:28:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Fixture only. TASK-306 handles idle writers and SEC-80 caps upstream reads. A reader making intermittent progress can keep write_all blocked after the upstream deadline.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Use a controlled slowly progressing reader to test a bounded fill lease and same-path waiter recovery. Preserve intentional fault controls.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at b491117. The upstream watchdog cannot interrupt downstream write_all.

Red at bcf3428 in GitLab workspace tests 29512. Trickling downstream kept a shared fill beyond its deadline.

GitLab workspace job 29747 at 7812125 passed the trickling-reader regression and deliberate pause control. Both sockets share the cold fill watchdog.
<!-- SECTION:NOTES:END -->
