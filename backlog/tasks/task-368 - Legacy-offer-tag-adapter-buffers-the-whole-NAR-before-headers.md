---
id: TASK-368
title: Legacy offer-tag adapter buffers the whole NAR before headers
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-17T04:53:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at c032cc3 (merge of 1cf67bc). LegacyIrohTagLibp2pAdapter::fetch_stream now delegates directly to native.fetch_stream(...) so legacy compat fetches stream incrementally in O(1) memory instead of collecting the entire NAR via NarStream::from_collected. Bite-proven by legacy_iroh_tag_adapter_streams_first_leaf_before_transfer_completes (first 64 KiB leaf arrives before pass-2 EOF is released; removing the override times out).
<!-- SECTION:FINAL_SUMMARY:END -->
