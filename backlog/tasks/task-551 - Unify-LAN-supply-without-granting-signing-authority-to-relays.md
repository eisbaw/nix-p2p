---
id: TASK-551
title: Unify LAN supply without granting signing authority to relays
status: To Do
assignee: []
created_date: '2026-12-21T14:28:00Z'
labels:
  - lan-share
  - security
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm current HEAD first. Extend TASK-524 and TASK-421 protections to the unified keyless serving path. No new signing authority or custom classification from unsigned hints.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Red then green tests preserve original trusted public and custom signatures and reject unsigned and untrusted keyless inputs.
- [ ] #2 Keep the upstream authority check and trusted builder policy.
<!-- AC:END -->
