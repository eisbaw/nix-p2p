---
id: TASK-321
title: Leech tests should assert the stream opened then failed, not just Unavailable
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-17T02:27:00Z'
labels:
  - testing
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
fabric-libp2p/tests/nar_transport.rs:574-580 and leech_seam.rs:172-176 now accept TransferError::Unavailable, which a failed dial or never-opened stream also produces (direct_fetch ignores dial errors, line 76), and a_leech_serves_nothing_to_a_reachable_peer has no in-test positive control. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (opus).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Both tests use fetch_nar_streaming_attributed (or equivalent) and assert FetchOutcome::OpenedThenFailed(Unavailable)
- [ ] #2 A broken route/dial makes the tests fail rather than pass
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e723ec5 (merge of d94363a). Added typed FetchOutcome::DroppedBeforeRequest(TransferError) in fabric-libp2p/src/swarm.rs (preserving transport.rs stale-connection fresh-dial retry for both NotOpened and DroppedBeforeRequest). Tightened both leech tests (nar_transport.rs & leech_seam.rs) to assert verified connection + post-open stream drop (OpenedThenFailed | DroppedBeforeRequest, never NotOpened) plus in-test positive control in a_leech_serves_nothing_to_a_reachable_peer. Bite-proven against closed port /tcp/1 and 15x stress-verified.
<!-- SECTION:FINAL_SUMMARY:END -->
