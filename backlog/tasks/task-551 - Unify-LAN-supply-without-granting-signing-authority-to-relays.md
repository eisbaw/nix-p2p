---
id: TASK-551
title: Unify LAN supply without granting signing authority to relays
status: Done
assignee: []
created_date: '2026-12-21T14:28:00Z'
updated_date: '2026-12-21T17:14:00Z'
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
- [x] #1 Red then green tests preserve original trusted public and custom signatures and reject unsigned and untrusted keyless inputs.
- [x] #2 Keep the upstream authority check and trusted builder policy.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on 4495ff1c. Job 42962 failed on missing relay opt-in before implementation. At 3c8eea25 job 43332 covered keyless trust rejection and signature retention. Jobs 43281 and 43282 verified explicit custom relay consent and original builder signatures. Job 43334 compared the public root signatures before and after restart. Custom metadata still requires authoritative absence and trusted builder keys.
<!-- SECTION:NOTES:END -->
