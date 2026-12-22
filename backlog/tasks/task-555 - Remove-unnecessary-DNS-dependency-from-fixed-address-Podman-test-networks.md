---
id: TASK-555
title: Remove unnecessary DNS dependency from fixed-address Podman test networks
status: Done
assignee: []
created_date: '2026-12-22T01:56:00Z'
updated_date: '2026-12-22T02:57:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirmed at d653d766. GitLab pipeline 1845 had nine failures before application startup including unchanged retry 45397. Aardvark failed to bind 10.211.34.1 port 53 even in tests on different subnets. These disposable networks use numeric addresses and application mDNS.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Run all nine affected scenarios successfully on GitLab with fixed-IP networks independent of Podman DNS, retaining multicast discovery and isolation assertions.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
GitLab pipeline 1851 passed all nine previously failing scenarios, jobs 45484, 45485 and 45520 through 45526. No application DNS or multicast configuration changes.
<!-- SECTION:NOTES:END -->
