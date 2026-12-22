---
id: TASK-555
title: Remove unnecessary DNS dependency from fixed-address Podman test networks
status: In Progress
assignee: []
created_date: '2026-12-22T01:56:00Z'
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
- [ ] #1 Run all nine affected scenarios successfully on GitLab with fixed-IP networks independent of Podman DNS, retaining multicast discovery and isolation assertions.
<!-- AC:END -->
