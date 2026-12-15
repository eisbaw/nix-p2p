---
id: TASK-372
title: 'HTTP listener: bound the header-read phase'
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
labels:
  - security
  - hardening
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1). daemon-core/src/server.rs:94-123, proc-supervisor/src/task_supervisor.rs:36,518-526: http1 serve_connection has no header-read timeout; a client holding partial headers keeps one of MAX_OWNED_TASKS=1024 slots forever, after which new connections are shed. Loopback by default (any local user), network-reachable with --listen.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Header read is bounded without capping long NAR bodies
- [ ] #2 Test: saturate with partial headers, new connections shed, then recovery after expiry
<!-- AC:END -->
