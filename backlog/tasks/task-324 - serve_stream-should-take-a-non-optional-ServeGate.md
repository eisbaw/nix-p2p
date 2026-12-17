---
id: TASK-324
title: serve_stream should take a non-optional ServeGate
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-17T04:53:00Z'
labels:
  - refactor
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Since admit_accepted_stream(&None) declines, run_accept_loop never spawns serve_stream with gate == None; the None => NotHeld branch in fabric-libp2p/src/nar.rs serve_stream / serve_stream_with_process_pools (~1547-1625, UNSERVED_STREAM_DEADLINE) is dead in production. Also stale comment daemon/src/main.rs:2557-2559. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (argon).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 serve_stream takes Arc<ServeGate>; the dead None branch is removed and callers compile
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at c032cc3 (merge of 8c7367b). StreamAdmission::Spawn now carries gate: Arc<ServeGate> directly and serve_stream / serve_stream_with_process_pools take non-optional Arc<ServeGate>, removing the dead None => NotHeld branch and UNSERVED_STREAM_DEADLINE; spawning serve_stream without a ServeGate is now unrepresentable at compile time.
<!-- SECTION:FINAL_SUMMARY:END -->
