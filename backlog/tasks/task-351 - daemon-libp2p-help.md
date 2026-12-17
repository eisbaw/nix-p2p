---
id: TASK-351
title: daemon-libp2p --help
status: Done
assignee: []
created_date: '2026-12-05T02:48:00Z'
updated_date: '2026-12-17T07:03:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at ddccf35 (merge of fa334ca). daemon-libp2p now supports --help and -h (prints usage + every accepted flag with value placeholder and default, exits 0), pinned by a flag-parity unit test asserting every flag accepted by parse_config appears in --help output.
<!-- SECTION:FINAL_SUMMARY:END -->
