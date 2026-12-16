---
id: TASK-392
title: Hedge public raw NARs at once when the holder is down
status: Done
assignee: []
created_date: '2026-12-15T13:53:00Z'
updated_date: '2026-12-16T12:00:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From the 2026-12-15 model panel (Kimi K3.1 Pro, Gemini Carbon, GPT 6.2 Astra) on never-slower (Kimi #5, Astra #4). raw_fallback.rs gives a raw peer up to 1 s for headers before asking the upstream; a holder frozen between its narinfo and the NAR request costs that second. Use current liveness at NAR time (skip a known-down holder) and/or start the upstream at t=0 for public raw NARs; reuse an already-verified upstream descriptor. Not for custom paths.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Freeze the holder after narinfo, before NAR: no +1 s; healthy peer serves without duplicate upstream bytes
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 7e6f8ff (commit 228d2ec). BoundedRawPeer takes a UsableHolders closure (wired from known_holders + peer_usable): a raw NAR whose known holders are all down skips the 1 s headers grace and hedges the upstream at once (hedged() helper). Privacy kept: only when the LAN provably cannot serve.
<!-- SECTION:FINAL_SUMMARY:END -->
