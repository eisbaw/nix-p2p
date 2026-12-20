---
id: TASK-548
title: Run adversarial multi-peer fairness tests in NixOS VMs on GitLab
status: To Do
assignee: []
created_date: '2026-12-20T06:28:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Extend existing VM coverage for SEC-62 through SEC-64. Keep the existing service-stop and listener takeover regressions intact. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Create separate abusive and healthy peers. Test slot saturation, reconnect churn and slow streams while a healthy peer requests a NAR.
- [ ] #2 Assert bounded healthy progress and capacity recovery against an uncontended control. Verify disabling fairness makes the test fail.
- [ ] #3 Schedule on GitLab KVM runners with isolated ports, teardown checks, bounded runtime and reproducible evidence.
<!-- AC:END -->
