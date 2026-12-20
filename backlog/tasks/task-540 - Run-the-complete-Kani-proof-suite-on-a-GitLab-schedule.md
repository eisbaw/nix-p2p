---
id: TASK-540
title: Run the complete Kani proof suite on a GitLab schedule
status: To Do
assignee: []
created_date: '2026-12-20T06:27:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Extend TASK-409. Standard CI selects four harnesses. Job 37522 verified 39 across four packages with compact logs. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Keep focused merge request proofs and add scheduled full just kani execution without starting unrelated jobs.
- [ ] #2 Compare verified harnesses against the current inventory. Fail on missing proofs, failures or incomplete runs. Preserve compact per-package summaries within the GitLab log budget.
- [ ] #3 Verify a deliberately broken assertion and an omitted harness both fail CI.
<!-- AC:END -->
