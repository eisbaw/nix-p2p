---
id: TASK-542
title: Pilot Paralegal for Rust information-flow policies in GitLab CI
status: Done
assignee: []
created_date: '2026-12-20T06:27:00Z'
updated_date: '2026-12-20T23:26:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Use TASK-541 policy examples to trace LAN-only identifiers into public DHT announcements and diagnostic logs. Evaluate async, trait and channel boundaries. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Run a pinned nonblocking GitLab job on representative production paths. Check one forbidden flow, one authorized disclosure and one redacted control.
- [x] #2 Measure missed flows and false positives against the same cases as the CodeQL pilot. Record whether to adopt and which rules can block merges.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed no existing analyzer on 145990f0. Job 40098 on 280a4d1a ran the locked Paralegal pilot with Rust nightly 2026-04-20. Verified sanitized disclosure.txt and runtime oracle. Four true positives (DHT key, direct log, generic trait, async), one missed channel leak, one false alarm on redaction and one correctly authorized publication. Analysis took 5475 ms and the script took 125 seconds excluding Nix setup. Keep Paralegal advisory only. !67 introduces a blocking behavioral check against the actual extraction boundaries. Neither test checks full daemon reachability.

A second GitLab run (40643, 5440 ms analysis) reproduced both mismatches on the common seven-case corpus. CodeQL has no figures for comparison due to TASK-543 licensing. Do not gate on either analyzer. Required job 41325 in !67 rejected the exposed-path mutation and passed restored behavior. The extractor also fails when the production privacy default changes. Pilot and deterministic regression gate merged as 83059b99.
<!-- SECTION:NOTES:END -->
