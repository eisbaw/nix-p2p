---
id: TASK-384
title: 'Raw fallback: a client hang-up does not stop the decoder and input tasks'
status: To Do
assignee: []
created_date: '2026-12-15T00:26:00Z'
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
- [ ] #1 Response body owns cancellation: input read and upstream open select against receiver closure; decoder input closes on cancel
- [ ] #2 Test: client drops mid-body -> decoder thread and input task end within a bound
<!-- AC:END -->
