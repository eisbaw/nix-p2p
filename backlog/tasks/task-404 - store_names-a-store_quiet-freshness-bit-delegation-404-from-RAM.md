---
id: TASK-404
title: 'store_names + a store_quiet freshness bit: delegation 404 from RAM'
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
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
