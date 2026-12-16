---
id: TASK-391
title: No LAN head start for public paths
status: Done
assignee: []
created_date: '2026-12-15T13:53:00Z'
updated_date: '2026-12-16T15:43:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From the 2026-12-15 model panel (Kimi K3.1 Pro, Gemini Carbon, GPT 6.2 Astra) on never-slower (Kimi #4, Carbon #4). daemon-libp2p/src/lan_metadata.rs narinfo race: upstream starts at once only when all holders are public AND known slower; otherwise an RTT-derived head start (250 ms unmeasured) delays upstream on every narinfo while a peer is frozen or slow. When holdings say the path is public (may_be_custom == Some(false)) start both at t=0: a healthy 1 ms peer still wins against a 46 ms upstream; a frozen one no longer delays. Custom/unknown keep the head start (privacy).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Frozen-peer cold narinfos show head_start_ms=0 for public paths
- [ ] #2 Healthy full-peer arm stays at its current ~55-60% of direct; custom-path tests still see no upstream request during the head start
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Landed with task-394 at 933bf94.

Landed in 933bf94 (commit 13df355).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (64fb190, merge of task-391): no LAN head start for public paths. Board left To Do by an earlier close; reconciled 2026-12-16.
<!-- SECTION:FINAL_SUMMARY:END -->
