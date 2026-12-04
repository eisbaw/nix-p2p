---
id: TASK-342
title: 'LAN holdings: more than 4096 servable paths'
status: To Do
assignee: []
created_date: '2026-12-04T18:11:00Z'
labels:
  - lan-share
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-335 caps the servable holdings set at 4096 paths (64 KiB, sent once per connection) with no eviction once full, so a desktop store of ~150k paths is mostly invisible to peers. Measured costs (evidence/task-335/holdings-bench.txt): exact encoding 16 B/path, 2.4 MB at 150k; probe ~0.2-0.4 us; host store listing 132k entries in 199-333 ms. Raise the cap or replace it with a byte budget plus a policy for what to list (recency of use, closure of recent builds), and keep the delta exchange.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A node with > 4096 servable paths lists all of them, or a documented subset chosen by a stated policy
- [ ] #2 Wire and memory cost at 150k paths measured and recorded
- [ ] #3 Tests for the limit/eviction behaviour
<!-- AC:END -->
