---
id: TASK-326
title: 'profile_budget: fix true.into() doc and scope From<bool> for Libp2pInstall'
status: To Do
assignee: []
created_date: '2026-12-03T19:12:00Z'
labels:
  - docs
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
daemon-core/src/profile_budget.rs:788-790, 829-830, 1155-1157 say the thin daemon-libp2p binary passes true.into(); it actually goes through OperatorContract::libp2p_install() (serve = profile.serves()). From<bool> + impl Into mainly serves tests. Also docs/profiling.md 'order of magnitude' overshoot is ~8x (1 GiB / 128 MiB). Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (opus).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Docs name the real caller path
- [ ] #2 From<bool> is #[cfg(test)] or its remaining production use is documented
- [ ] #3 Overshoot wording states ~8x with the defaults
<!-- AC:END -->
