---
id: TASK-312
title: >-
  Daemon discovers itself as the only provider and dials itself through relay
  circuits
status: Done
assignee: []
created_date: 2026-10-07 05:17
updated_date: '2026-12-16T16:29:00Z'
labels:
  - bug
  - discovery
  - lan
dependencies: []
references:
  - fabric-libp2p/src/transport.rs
  - daemon-core/src/discovery.rs
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed 2026-10-07 on a deployed lan-share host. For hello (a path in the host store), kad returned one provider record, which was the local peer itself, with only p2p-circuit addresses through the other two peers. The fabric attempted an exact authorized dial to its own PeerId, which failed (`NAR fetch UNREACHABLE`). The narinfo had already been rewritten to raw, so this ended in the TASK-310 404. The 22 relay-only UNREACHABLE events in the preceding week included this self-dial pattern in samples (not exhaustively checked). The same thing would happen after a local GC removes a path whose provider record is still live.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Provider records of the local PeerId are never selected as a remote source (filtered before dial and before the raw rewrite decision); unit test covers it.
- [ ] #2 A locally announced path that is no longer in the local store is withdrawn or ignored instead of advertised; regression covers GC after announce.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Hypothesis from review, unverified: with --lan-share-custom-builds the generic announce-after-fetch is disabled and supply goes through `LanAfterFetch`, or LAN alias admission in `LocalLanMetadata::produce`, which admits and announces any local path. Either could produce the self provider record. Check these first.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Verified ALREADY FIXED on master by 76756c4 (never fetch from this node's own provider record): the rule lives at the two provider-record consumers in daemon-core/src/peer_source.rs (NAR fetch retains out self and folds only-self into the absent outcome; raw-serve worth_asking returns false for self, narinfo stays verbatim). Existing test peer_source::own_provider_record_is_never_a_source covers it. Residual noted: peer-side GC-triggered withdrawal does not exist (our stale records stay until TTL; peers serve_decline) - recorded as an open edge, no code change.
<!-- SECTION:FINAL_SUMMARY:END -->
