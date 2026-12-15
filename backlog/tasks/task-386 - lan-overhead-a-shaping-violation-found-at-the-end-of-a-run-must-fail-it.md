---
id: TASK-386
title: 'lan-overhead: a shaping violation found at the end of a run must fail it'
status: To Do
assignee: []
created_date: '2026-12-15T08:50:00Z'
labels:
  - performance
  - measurement
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-369: scripts/lan_overhead.py checks upstream shaping at start (aborts) and at end (only recorded). A run whose shaping broke mid-run measured a different link than claimed; a tool error is a FAIL.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 An end-of-run shaping violation makes the gate FAIL with the reason
- [ ] #2 Self-test check that bites
<!-- AC:END -->
