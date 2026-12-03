---
id: TASK-320
title: Test per-axis libp2p install flags through derive_contract/build_contract
status: To Do
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-03T20:59:00Z'
labels:
  - testing
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
daemon-libp2p/src/main.rs build_contract sets libp2p_serve_installed/libp2p_announce_installed, but the HIGH#2 test (daemon-core/src/operator.rs, mixed-composite render) builds the contract by hand, so regressing the composition-root wiring stays green. Wiring is correct today. Source: 2026-12-03 multi-model review of the TASK-303 follow-up. The composite daemon (and its derive_contract) was removed in TASK-327; only the daemon-libp2p site remains.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A daemon-libp2p test drives build_contract for a serving and a non-serving profile and asserts both install flags
- [ ] #2 Reverting the build_contract wiring reddens that test
<!-- AC:END -->
