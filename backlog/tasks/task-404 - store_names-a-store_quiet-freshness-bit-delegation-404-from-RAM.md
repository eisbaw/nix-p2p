---
id: TASK-404
title: 'store_names + a store_quiet freshness bit: delegation 404 from RAM'
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
updated_date: '2026-12-16T15:43:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-397
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi) 2026-12-16 - the candidate design to close cold no-peer 102% -> 100% WITHOUT the batch-ask protocol. (1) LocalLanMetadata::holdings() exports only self.answers (admitted paths); include the full store_names fingerprint set (filenames only, no nix path-info) so the pushed Exact set covers every /nix/store entry. (2) HoldingsMessage/KEEPALIVE carries store_quiet: bool - true iff /nix/store mtime is unchanged since the pushed snapshot scan (the PUSH_TICK stat is 1 syscall/200ms). (3) delegate_absent_probe returns the 404 from memory (no ask_peers) when every skipped peer reports store_quiet AND the hash is not in its set: provably absent, because produce() rescan would find the same store. Belt: once-per-burst RTT-bounded barrier probe for the <200ms window. Needs MAX_HOLDINGS_BYTES_PER_PEER raised for full stores (128 KiB -> ~2 MiB at 130k entries).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Cold no-peer paired tournament at or below 100% (102% today)
- [ ] #2 The custom-lag canary still passes: a path built <200 ms before the ask is still served (the burst barrier covers it)
- [ ] #3 Peer-side cost: one store stat per PUSH_TICK, no nix path-info
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-16: mechanism VERIFIED firing in the tournament (131-147 instant RAM 404s per burst, p50 0 ms; ask only for the canary). The paired run happened at load 21->14 and read 103% [102-109] - indistinguishable from the pre-change 102% at load 5-7. AC#1 (<=100%) needs ONE quiet paired run; the narinfo-phase span (1.6-5.2 s vs direct 0.6 s) with instant 404s suggests the remaining per-path cost is Nix's second (upstream) lookup after each daemon 404 - i.e. the two-substituter floor plus ~40 upstream-served narinfos. Queued with the deployment walk.

Mechanism landed and verified (c23bc06); the quiet-run re-measurement rides the TASK-400 rebuild window. Board reconciled 2026-12-16.
<!-- SECTION:NOTES:END -->
