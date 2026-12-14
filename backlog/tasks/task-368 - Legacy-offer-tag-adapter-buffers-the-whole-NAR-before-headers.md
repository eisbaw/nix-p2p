---
id: TASK-368
title: Legacy offer-tag adapter buffers the whole NAR before headers
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-14T23:45:00Z'
labels:
  - performance
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #15). fabric-libp2p/src/fabric.rs:275-283, transport.rs:401-439, peer-fabric/src/capabilities.rs:433-442: the Iroh-tag->libp2p compat adapter overrides fetch but not fetch_stream, so the default fetch_stream collects the full NAR (NarStream::from_collected): memory O(NAR) and time-to-first-byte = full transfer.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Adapter delegates fetch_stream to native.fetch_stream
- [ ] #2 Test: first leaf reaches the consumer before the transfer completes through the compat tag
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Overlaps TASK-62 AC#6 (no whole-object collect at the transport boundary).
<!-- SECTION:NOTES:END -->
