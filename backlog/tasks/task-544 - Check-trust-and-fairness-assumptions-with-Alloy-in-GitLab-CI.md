---
id: TASK-544
title: Check trust and fairness assumptions with Alloy in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:28:00Z'
updated_date: '2026-12-20T20:27:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Model custom metadata authorization, LAN disclosure and peer admission using bounded states. Distinguish origin hits, authenticated misses, errors and timeouts. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Specify allowed examples as well as forbidden transitions. Check whether a single peer can consume all reserved capacity under stated identity assumptions.
- [x] #2 Run a headless bounded check in GitLab with explicit scopes. Retain counterexamples and demonstrate a weakened 404 or reservation rule fails.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed missing trust model on b62e8853. GitLab !63 job 39559 passed and retained synthetic JSON witnesses. Reviewed archive includes weak-origin Only404 and FailClosed and weak-cap Reserve counterexamples. Restored scope 4 model passed six assertions and produced all five examples. At 64 slots modeled as four blocks with two peers, a single identity cannot take all slots, but one actor with two identities can. With 16 slots the floor of 25 lets one identity saturate the provider. Keep the bounded policy check, with no claim about actor identity, scheduling or throughput.

Merged !63 as 7a1be24c after all 125 automatic jobs passed.
<!-- SECTION:NOTES:END -->
