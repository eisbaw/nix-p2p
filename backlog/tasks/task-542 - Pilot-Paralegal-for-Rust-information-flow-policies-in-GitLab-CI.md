---
id: TASK-542
title: Pilot Paralegal for Rust information-flow policies in GitLab CI
status: To Do
assignee: []
created_date: '2026-12-20T06:27:00Z'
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
- [ ] #1 Run a pinned nonblocking GitLab job on representative production paths. Check one forbidden flow, one authorized disclosure and one redacted control.
- [ ] #2 Measure missed flows and false positives against the same cases as the CodeQL pilot. Record whether to adopt and which rules can block merges.
<!-- AC:END -->
