---
id: TASK-416
title: SEC-06 Isolate untrusted merge requests from shared CI runner state
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:39:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. Check .gitlab-ci.yml workflow and flake.nix shared Cargo target. Verify actual runner access, executor isolation and merge request rules before assuming untrusted jobs can reach the same account or Podman state.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Demonstrate isolation of untrusted jobs from trusted builds and other projects using a disposable test or configuration evidence. Record any unavailable runner evidence explicitly.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
At 6f34981 the workflow accepts merge_request_event and uses linux/nix. Project runner 2 is an unlocked instance runner with that tag and access_level not_protected. Project job 10495 reports the Shell (bash) executor. No cross-project writes or untrusted pipelines were attempted. Actual user isolation and untrusted submission rights remain unverified. Isolation needs runner-side controls because an untrusted branch can change its own CI commands and tags.

Disposition from the project owner. GitLab CI security is outside the project threat model. The project uses this runner tag but does not rely on it for production deployment. Closed without changing CI or asserting that runner isolation was established.
<!-- SECTION:NOTES:END -->
