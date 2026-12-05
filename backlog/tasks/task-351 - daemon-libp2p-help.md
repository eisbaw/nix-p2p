---
id: TASK-351
title: daemon-libp2p --help
status: To Do
assignee: []
created_date: '2026-12-05T02:48:00Z'
labels:
  - ux
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the docs review: daemon-libp2p --help prints 'unknown flag --help' and exits 2, so the only reference for flags is parse_config in daemon-libp2p/src/main.rs. Print the flags (name, value, default, one line each) and exit 0; keep the docs' flag lists pointing at it.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 daemon-libp2p --help exits 0 and lists every flag parse_config accepts
- [ ] #2 A test fails when a flag is added to parse_config without a help line
<!-- AC:END -->
