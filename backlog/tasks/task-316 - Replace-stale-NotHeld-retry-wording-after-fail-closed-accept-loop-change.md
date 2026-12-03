---
id: TASK-316
title: Replace stale NotHeld/retry wording after fail-closed accept-loop change
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-03T19:23:00Z'
labels:
  - docs
  - hardening
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
After HIGH#1 a missing serve gate drops the stream (fetcher sees Unavailable), and there is no same-provider retry: daemon-core/src/peer_source.rs:342 moves to the next offer, then upstream fallback. Stale text: docs/peer-fabric-seam.md:325,329 (says None => NotHeld; leech test gets NotHeld); fabric-libp2p/src/nar.rs ~1477 (serve_stream doc), ~2381, ~2556, ~2607, ~2748 ('fetcher retries within the TCB once the gate installs'); fabric-libp2p/src/server.rs:14-17 and ~142 (ServeTeardown::drop comment); fabric-libp2p/tests/nar_transport.rs:556; leech_seam.rs assert message. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (gpt+opus; seam doc verified).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 No doc or comment claims a missing gate answers NotHeld
- [x] #2 Docs describe the real recovery path (next offer / provider, then upstream substituter), not a same-provider retry
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Reworded nar.rs (ServeCounters/ServeGate docs, with_serve_concurrency, admit_accepted_stream, serve_stream), server.rs (module doc, ServeTeardown::drop), daemon/src/main.rs consume-only comment, nar_transport.rs/leech_seam.rs messages and docs/peer-fabric-seam.md: a missing gate drops the stream, and the fetcher falls back to the next offer then upstream (no same-provider retry). NotHeld is kept only where still true (stale inactive-gate snapshot).
<!-- SECTION:FINAL_SUMMARY:END -->
