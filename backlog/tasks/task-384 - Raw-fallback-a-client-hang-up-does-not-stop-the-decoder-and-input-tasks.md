---
id: TASK-384
title: 'Raw fallback: a client hang-up does not stop the decoder and input tasks'
status: Done
assignee: []
created_date: '2026-12-15T00:26:00Z'
updated_date: '2026-12-18T03:46:00Z'
labels:
  - lan-share
  - hardening
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the cross-model review (GPT 6.1 Sol) of branch task-353 at ea88aaa (#5). daemon-core/src/raw_fallback.rs: dropping ChannelBody drops only the output receiver; the async input task keeps awaiting compressed.frame() and the blocking decoder waits on its input channel until the next send. During continuation a hang-up while the peer stalls can still open the upstream.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Response body owns cancellation: input read and upstream open select against receiver closure; decoder input closes on cancel
- [x] #2 Test: client drops mid-body -> decoder thread and input task end within a bound
- [x] #3 Re-confirm SEC-40 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Drop downstream during pending continuation body and require prompt upstream release without new data.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
SEC-40 review at 098afda. Cancel continuation reads on downstream disconnect. daemon-core/src/raw_fallback.rs continued awaits rest.body.frame after a 200 without noticing cancellation. A stalled stream can retain decoder work.

Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22024. Disconnect after a continued body frame left the upstream open beyond 2s.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Direct decoder, stalled peer and pending continuation disconnects all released work within the test bounds.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 7e6f8ff (commit 9fc8a8e). Every await behind a ChannelBody selects against the client's receiver closure: a hang-up stops the input task (dropping the upstream body + the decoder input channel) and the continuation driver never opens the upstream for a gone client. 2 tests, both fail on the old pipeline.
<!-- SECTION:FINAL_SUMMARY:END -->
