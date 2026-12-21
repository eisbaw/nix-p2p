---
id: TASK-545
title: Measure security regression strength with cargo-mutants in GitLab CI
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
Re-confirm the gap on current HEAD before implementation. Extend TASK-282 with automated mutation testing for dial admission, signed metadata, publication policy and resource budgets. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Run a time-bounded changed-code pilot on merge requests and a broader scheduled sample. Separate survived, caught, timed-out and unbuildable mutations.
- [x] #2 Confirm representative removed guards are caught. Report surviving mutations and define a reviewed blocking policy for critical rules.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Confirmed no mutation gate on 9839bd4e. Deliberately incomplete fixture exposed a missed mutation. The initial CI harness failed on incompatible --jobs and --in-place flags. Corrected !61 pipeline 1665 passed all 121 automatic jobs. Job 39431 caught the four selected guard mutations for LAN provenance, public publication, signature validation and serve capacity in about six minutes. Broader pipeline 1666 job 39415 caught all eight mutations in about ten minutes. Zero survived, timed out or were unbuildable. Block changes for any selected outcome other than caught, including selector drift and infrastructure errors. Review any changes to the narrow critical list. This does not measure unrelated source lines.

Combined !67 pipeline 1714 job 41303 caught all four selected regressions after integration. Merged as 83059b99 and verified schedule 20 on master Tuesdays at 05:30 UTC.
<!-- SECTION:NOTES:END -->
