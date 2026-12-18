---
id: TASK-503
title: >-
  SEC-73 Preserve verified LAN registrations when fetched candidates fail
  verification
status: Done
assignee: []
created_date: '2026-12-18T12:37:00Z'
updated_date: '2026-12-18T13:02:00Z'
labels:
  - security
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
LAN eligible_provisions registers an unverified path before verifying bytes. Failed materialised candidates leave phantom holdings or replace valid supplies. Different from TASK-460 alias retirement and TASK-56 serving gate.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD before fixing
- [x] #2 Regression test multiple mismatches and preservation of existing verified bindings, then verify before publishing
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 44c8f7d in eligible_provisions registering LAN supply before verification.

Red at e504a1e in GitLab cargo-test job 28782. All 64 invalid keys were retained, mismatched backing displaced the verified path, and oversized supply became visible.

GitLab job 28904 at a1357bc passed the mismatch, existing binding, oversized and exact-limit single-dump tests. Only the separate SEC-74 regression failed.
<!-- SECTION:NOTES:END -->
