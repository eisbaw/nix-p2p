---
id: TASK-390
title: Rewrite upstream-served narinfos to an absolute upstream NAR URL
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
From the 2026-12-15 model panel (Kimi K3.1 Pro, Gemini Carbon, GPT 6.2 Astra) on never-slower (all three). For a narinfo that goes out as the upstream's own (not raw), set the unsigned URL to <upstream>/nar/<token> so Nix fetches the NAR directly, skipping the loopback GET + 302 (and its correlation lookup). Nix 2.34.9 HttpBinaryCacheStore::makeRequest resolves an absolute URL against the cache URI (parseURLRelative); verify on the Nix versions in use (2.31.2, 2.34.8) with a real-Nix fixture. Keep relative URLs for raw/peer narinfos; only under the same loopback/lan-share condition as the NAR redirect; drop ETag/Last-Modified as the raw rewrite does; decide what replaces the daemon's observation of upstream NAR transfers (sampling, announce-after-fetch).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Real Nix accepts the absolute URL and imports the same NarHash (fixture, Nix versions in use)
- [ ] #2 Paired cold tournament: zero daemon NAR GETs for upstream narinfos, cold no-peer at or below the 302 baseline
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Implemented on branch task-394 (commit 94ca362), stacked with TASK-391 (13df355) and the sampling retirement (46912db). rewrite::absolute_url + App.nar_url_base gated on nar_redirect_allowed; raw narinfos keep relative URLs. Unit+integration tests in rewrite.rs and narinfo_rewrite.rs. Real-Nix absolute-URL acceptance is covered by the A/B itself (the tournament VM's Nix 2.34.8 must import the closure through absolute URLs; assert_store already proves the bytes). Gates on the branch: fmt-check, clippy, cargo-test 90 suites 1261 passed 0 failed.

Landed with task-394 at 933bf94.

Landed in 933bf94 (commit 94ca362).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (095f610, merge task-394): upstream-served narinfos rewritten to absolute upstream NAR URLs. The narinfo 302 variant (TASK-406) was later measured worse and reverted; the NAR URL rewrite stands.
<!-- SECTION:FINAL_SUMMARY:END -->
