---
id: TASK-372
title: 'HTTP listener: bound the header-read phase'
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T11:37:00Z'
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
- [x] #1 Header read is bounded without capping long NAR bodies
- [x] #2 Test: saturate with partial headers, new connections shed, then recovery after expiry
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 9c7cf6e (commit 536618b). hyper 1.11's http1::header_read_timeout(30 s) + an installed TokioTimer (the timeout is silently ignored without one - verified in the registry source): the timer arms only while a head read is pending and drops the instant it completes, so long NAR bodies and idle keep-alive are never capped; header-timeout closes are classified normal. Bite: with the old builder, partial_head_saturation_sheds_then_recovers_after_the_bound fails at the recovery assertion (saturation of all 1024 slots -> new request shed -> bound expires -> slots free and served, via paused tokio time).
<!-- SECTION:FINAL_SUMMARY:END -->
