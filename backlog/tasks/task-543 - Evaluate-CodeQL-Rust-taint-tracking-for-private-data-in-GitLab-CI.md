---
id: TASK-543
title: Evaluate CodeQL Rust taint tracking for private data in GitLab CI
status: In Progress
assignee: []
created_date: '2026-12-20T06:27:00Z'
updated_date: '2026-12-20T23:28:00Z'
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
- [ ] #1 Model transformations, logging, publication and explicit sanitizers. Confirm planted leaks are reported and allowed cases pass.
- [ ] #2 If permitted, run a nonblocking GitLab pilot, retain sanitized paths and compare precision, runtime and coverage. Document any licensing or technical blocker and recommend one approach.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed absence of CodeQL and private GitLab visibility. No paid license established for automated database generation on the private GitLab sources beyond the release mirror. See https://github.com/github/codeql-cli-binaries/blob/main/LICENSE.md and security/flows/README.md. No database or source export. Disclosure.ql models two private sources, positive authorized flow, seven sinks, a discovery-key transform and a default-only sanitizer. Query reviewed statically, not compiled or measured. The shared runtime probes passed in job 40098. CodeQL detection and performance remain unverified. Recommend the behavioral checks and keep Paralegal exploratory given one missed channel and one redaction false alarm. Do not enable CodeQL without confirmed rights.

Confirmed that the project LICENSE is MIT. The separate CLI automation terms still require appropriate hosting and maintenance or separate paid coverage. Integration !67 job 41325 confirmed the behavioral red and green controls, not CodeQL. Criterion 1 remains unverified for the analyzer.

2026-12-21 owner confirmed a qualifying license for this repository. This resolves the prior licensing question. Proceed with a pinned private runner pilot. Reassess both criteria from actual query results.
<!-- SECTION:NOTES:END -->
