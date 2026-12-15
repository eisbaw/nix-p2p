---
id: TASK-366
title: Lagged-holdings retry skips the LAN verdict
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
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
