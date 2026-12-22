---
id: TASK-559
title: >-
  Avoid redundant upstream continuation when a peer NAR frame has already
  arrived
status: In Progress
assignee: []
created_date: '2026-12-22T12:30:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on HEAD. In raw_fallback.rs the duration includes the incoming frame but the progress projection excludes its bytes. The last peer frame can be discarded to start an upstream fetch. TASK-398 covered waiting for EOF, not this earlier decision.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Demonstrate the redundant origin lookup on the last verified peer frame with deterministic timing before fixing.
- [ ] #2 Count the arrived bytes in the speed estimate, preserve the true continuation offset, integrity and stall bounds, and measure in paired GitLab VMs.
<!-- AC:END -->
