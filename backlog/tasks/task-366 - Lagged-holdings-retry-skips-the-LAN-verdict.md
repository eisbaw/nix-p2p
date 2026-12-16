---
id: TASK-366
title: Lagged-holdings retry skips the LAN verdict
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T09:45:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Kimi 3.1). daemon-libp2p/src/lan_metadata.rs ~1543: an answer from a peer skipped by stale holdings is returned via lan_response(bytes) without self.verdict(...), so a below --lan-min-peer-bandwidth custom holder is used (Refuse bypassed). Upstream had no 200 there, so PreferUpstream does not apply; Refuse does.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The fallback answer goes through the same verdict as the primary race
- [ ] #2 Test: lagged answer from a below-minimum custom holder still yields 404
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (merge of d73a0a2 + the delegation-verdict follow-on at 4d92635). The lagged-holdings retry runs its answer through self.verdict (Refuse -> 404); bite test fails on the old code (200 + LAN bytes). Gates: 90 suites, 1281 passed. The delegation's lagged answer got the same fix (test a_delegated_lagged_answer_the_verdict_refuses_is_a_404).
<!-- SECTION:FINAL_SUMMARY:END -->
