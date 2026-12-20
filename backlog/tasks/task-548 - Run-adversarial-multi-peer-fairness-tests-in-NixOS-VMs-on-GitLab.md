---
id: TASK-548
title: Run adversarial multi-peer fairness tests in NixOS VMs on GitLab
status: Done
assignee: []
created_date: '2026-12-20T06:28:00Z'
updated_date: '2026-12-20T23:26:00Z'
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
- [x] #1 Create separate abusive and healthy peers. Test slot saturation, reconnect churn and slow streams while a healthy peer requests a NAR.
- [x] #2 Assert bounded healthy progress and capacity recovery against an uncontended control. Verify disabling fairness makes the test fail.
- [x] #3 Schedule on GitLab KVM runners with isolated ports, teardown checks, bounded runtime and reproducible evidence.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed missing end-to-end saturation control on 496dab9e. GitLab scheduled KVM job 39904 used three peers on guest loopback and ephemeral ports. Disabling the cap let the attacker take all 32 slots and the healthy NAR failed. Production held one identity to 25, completed three loaded requests in 5.67 to 6.29 ms within an 853 ms bound from the 44.11 ms baseline, recovered capacity after each disconnect and passed metadata, holdings and listener cleanup checks. Timings establish bounded progress only. No multi-identity or small-provider guarantee.

One later negative-control run (40164) failed to saturate. Negotiated streams can be dropped on a full inbound channel. Replaced burst setup with a wait for each admission or refusal. Rechecked both weak and production builds in scheduled run 40986 and !67 job 41391. Weak occupied all 32 and excluded the healthy request. Production held 25 and recovered through three rounds. Merged as 83059b99. Verified master schedule 23 Saturdays at 05:10 UTC.
<!-- SECTION:NOTES:END -->
