---
id: TASK-320
title: Test per-axis libp2p install flags through derive_contract/build_contract
status: To Do
assignee: []
created_date: '2026-12-03T19:12:00Z'
labels:
  - testing
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
daemon/src/main.rs:686-687 and daemon-libp2p/src/main.rs:346-347 set libp2p_serve_installed/libp2p_announce_installed, but the HIGH#2 test (daemon-core/src/operator.rs ~2210) builds the contract by hand, so regressing the composition-root wiring stays green. Wiring is correct today. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (all 3).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A daemon test drives derive_contract for iroh-provider + --libp2p-mdns and for --libp2p-provider and asserts both flags
- [ ] #2 A daemon-libp2p test drives build_contract for a serving and a non-serving profile
- [ ] #3 Reverting either wiring site reddens a test
<!-- AC:END -->
