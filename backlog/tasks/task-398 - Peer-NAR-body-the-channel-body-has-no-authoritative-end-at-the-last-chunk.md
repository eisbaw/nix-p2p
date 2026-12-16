---
id: TASK-398
title: 'Peer NAR body: the channel body has no authoritative end at the last chunk'
status: Done
assignee: []
created_date: '2026-12-16T07:02:00Z'
updated_date: '2026-12-16T14:43:00Z'
labels:
  - observability
  - lan-share
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
VerifiedRawBody (the upstream raw path) now ends authoritatively at its final verified chunk (fixed at 9f98d49, restoring the VM test's S1 byte-identity line that had been red since the raw fallback landed). The PEER path's ChannelBody still needs an extra poll for its EOF frame, so a Nix client that closes after exactly Content-Length bytes can cancel it mid-accounting: a false 'substitution-aborted' with the full byte count and a lost 'substituted' line (seen in the tournament's frozen arm). Fix the same way: the channel producer marks the last chunk (an enum variant or a sentinel) so ChannelBody.is_end_stream() is authoritative at it.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Tournament frozen arm: no substitution-aborted lines with full byte counts; the substituted line appears
- [ ] #2 Unit test that bites
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e542132 (commit 66adc01). The peer channel-body producer marks the final chunk (empty-Ok sentinel) and ChannelBody.is_end_stream() is authoritative at it: a peer frozen after its last byte no longer causes a stall bound + wasteful upstream continuation + false substitution-aborted (seen in frozen tournament arms). The over-NarSize test changed semantics honestly: bytes past the promise are dropped while the verified promised bytes complete (the old error required exactly the removed poll). Bite: a_frozen_peer_who_sent_everything_still_ends_the_body fails on old code.
<!-- SECTION:FINAL_SUMMARY:END -->
