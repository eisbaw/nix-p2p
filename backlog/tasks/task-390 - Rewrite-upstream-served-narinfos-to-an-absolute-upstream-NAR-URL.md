---
id: TASK-390
title: Rewrite upstream-served narinfos to an absolute upstream NAR URL
status: To Do
assignee: []
created_date: '2026-12-15T13:53:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From the 2026-12-15 model panel (Kimi K3.1 Pro, Gemini Carbon, GPT 6.2 Astra) on never-slower (all three). For a narinfo that goes out as the upstream's own (not raw), set the unsigned URL to <upstream>/nar/<token> so Nix fetches the NAR directly, skipping the loopback GET + 302 (and its correlation lookup). Nix 2.34.9 HttpBinaryCacheStore::makeRequest resolves an absolute URL against the cache URI (parseURLRelative); verify on the Nix versions in use (2.31.2, 2.34.8) with a real-Nix fixture. Keep relative URLs for raw/peer narinfos; only under the same loopback/lan-share condition as the NAR redirect; drop ETag/Last-Modified as the raw rewrite does; decide what replaces the daemon's observation of upstream NAR transfers (sampling, announce-after-fetch).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Real Nix accepts the absolute URL and imports the same NarHash (fixture, Nix versions in use)
- [ ] #2 Paired cold tournament: zero daemon NAR GETs for upstream narinfos, cold no-peer at or below the 302 baseline
<!-- AC:END -->
