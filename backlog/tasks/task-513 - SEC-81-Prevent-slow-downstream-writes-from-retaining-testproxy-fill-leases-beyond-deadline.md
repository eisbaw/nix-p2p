---
id: TASK-513
title: >-
  SEC-81 Prevent slow downstream writes from retaining testproxy fill leases
  beyond deadline
status: To Do
assignee: []
created_date: '2026-12-18T14:15:00Z'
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
- [ ] #1 Re-confirm on current HEAD before fixing
- [ ] #2 Use a controlled slowly progressing reader to test a bounded fill lease and same-path waiter recovery. Preserve intentional fault controls.
<!-- AC:END -->
