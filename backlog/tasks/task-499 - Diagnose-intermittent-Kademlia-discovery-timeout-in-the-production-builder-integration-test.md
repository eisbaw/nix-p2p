---
id: TASK-499
title: >-
  Diagnose intermittent Kademlia discovery timeout in the production builder
  integration test
status: To Do
assignee: []
created_date: '2026-12-18T11:02:00Z'
labels:
  - test
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on current HEAD before fixing. Job 27609 at f2bbb36 failed in daemon-libp2p/tests/libp2p_production_path.rs:353 after 25 seconds with Unavailable(InsufficientRouting). The unchanged case passed in job 27232 at cc67478. TASK-174 changes routing semantics, it does not cover this test readiness question. The seeded route count alone need not imply an answering bootstrap. Root cause unconfirmed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm with repeated GitLab runs on current HEAD and record SHA, connection state and bootstrap result before any fix. Close with evidence if stale.
- [ ] #2 If reproduced distinguish a real routing failure from fixture readiness. Retain the production consumer builder, no direct provider injection and unchanged deadline. Add a failing regression before fixing.
<!-- AC:END -->
