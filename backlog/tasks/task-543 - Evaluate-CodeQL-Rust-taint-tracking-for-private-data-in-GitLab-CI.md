---
id: TASK-543
title: Evaluate CodeQL Rust taint tracking for private data in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:27:00Z'
updated_date: '2026-12-21T00:52:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Compare with the Paralegal pilot using TASK-541 sources and sinks. Check license and runner compatibility before deployment. Keep source and results on approved infrastructure. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Model transformations, logging, publication and explicit sanitizers. Confirm planted leaks are reported and allowed cases pass.
- [x] #2 If permitted, run a nonblocking GitLab pilot, retain sanitized paths and compare precision, runtime and coverage. Document any licensing or technical blocker and recommend one approach.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed no CodeQL deployment on 145990f0. Project uses MIT. After reviewing the separate CLI terms the owner confirmed qualifying coverage for this private repository on 2026-12-21. Keep the database, raw output and source on the authorized runner. See security/flows/README.md. Reproduce with nix develop -c just security-codeql.

GitLab !68 pinned CodeQL 2.27.7 and codeql/rust-all 0.2.27. Job 41607 found one of five planted leaks in 553 s. With explicit conversion, render and async summaries job 41747 found four in 465 s. Both missed same-thread channel delivery. Resolving the explicit std mpsc path and matching variable bindings from the same tuple yielded all five in job 41892 on b7651eee. Verified all six expected positive pairs including authorized disclosure. Neither safe case raised a false alarm. The additional separate-channel control also stayed clean. The sanitized artifact reports 118246 ms extraction, 244490 ms query and decode, 393 s total excluding Nix setup.

Compared with Paralegal job 40098 (one miss, one false alarm, 125 s), CodeQL now covers more cases but takes longer. These are custom summaries tuned on the probes. Keep CodeQL advisory, Paralegal manual and the runtime behavior gate required. No claim about arbitrary daemon call sites, cloned handles, reassignment, delivery order or third-party logging.

Merged !68 as f4e016db after 129 automatic jobs passed in pipeline 1742. Both custom LAN restart scenarios passed after waiting for process exit and supply lock release. The dead-holder job passed all six checks on retry after an initial missing Nix derivation.
<!-- SECTION:NOTES:END -->
