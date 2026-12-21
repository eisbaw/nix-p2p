---
id: TASK-552
title: Measure keyless LAN delivery parity across supplier restarts in NixOS VMs
status: To Do
assignee: []
created_date: '2026-12-21T14:28:00Z'
labels:
  - lan-share
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm current HEAD first. Extend TASK-340 with paired keyless and signing-enabled controls and provider restart. Prior evidence GitLab jobs 42368, 42494, 42515.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Measure direct, full and restarted cold and warm with the same workload and report peer use and upstream bytes.
- [ ] #2 Compare keyless with signing enabled and investigate any repeatable regression.
<!-- AC:END -->
