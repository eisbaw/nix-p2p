---
id: TASK-346
title: Network tests flaky in a loaded full workspace run
status: To Do
assignee: []
created_date: '2026-12-04T20:54:00Z'
labels:
  - tests
  - flaky
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-344's first cargo test --workspace --no-fail-fast at high host load had 7 failures in nar_transport, nat_traversal and node_locator_discovery ('address already in use' on port-reuse dials, DHT quorum misses); each target passed 3/3 alone and the second full run passed (1163/0). Find the shared-port and quorum races and make them deterministic without weakening assertions.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The three targets pass in a loaded full workspace run 5 times in a row
- [ ] #2 No assertion weakened
<!-- AC:END -->
