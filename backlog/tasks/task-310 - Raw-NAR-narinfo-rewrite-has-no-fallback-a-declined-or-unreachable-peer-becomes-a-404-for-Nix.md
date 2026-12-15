---
id: TASK-310
title: >-
  Raw-NAR narinfo rewrite has no fallback: a declined or unreachable peer
  becomes a 404 for Nix
status: Done
assignee: []
created_date: 2026-10-07 05:17
updated_date: '2026-12-15T09:08:00Z'
labels:
  - bug
  - nix-contract
  - lan
dependencies: []
references:
  - daemon-core/src/server.rs
  - daemon-core/src/discovery.rs
  - scripts/live_overhead.py
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed on a deployed lan-share host on 2026-10-07. When the provider lookup finds a holder, `respond_narinfo` rewrites the narinfo to a raw `nar/<hash>.nar` URL. If the peer then declines ("serve in-flight budget is full") or cannot be dialled, the daemon logs `p2p miss (... a p2p source cannot resolve an UpstreamPath (no URL)); falling back to upstream`. But the public cache has no raw .nar, so Nix receives `file 'nar/<h>.nar' does not exist in binary cache`.

Impact:
- With cache.nixos.org as a second substituter, Nix recovers by downloading the path again from there. In the cold php-with-extensions run, 39 of 121 paths went through this path, contributing to 42.4 s via nix-p2p against about 11.9 s direct.
- With the daemon as the only substituter, the realisation fails outright. Reproduced with `nix-store --store <private> --realise <hello> --option substituters http://127.0.0.1:18082`.

The narinfo promised bytes that the daemon cannot guarantee to deliver.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Regression (container or VM): the daemon is the sole substituter, the narinfo is rewritten to raw, and the provider declines or is unreachable at NAR time. Nix realises the path with correct NarHash and no 404. Observe the old failure first.
- [ ] #2 The fix keeps signatures and NarHash verification intact; for example: fetch the upstream compressed NAR and stream it decompressed, or only rewrite after a provider has admitted the transfer. The chosen approach is documented.
- [ ] #3 `just live-overhead realise` shows nix_404_retries=0 in a run where peers decline.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Review findings (2026-10-07):
- There are two raw-rewrite sites, and the fix must cover both: (1) `respond_narinfo` / `will_serve_raw` in daemon-core/src/server.rs; (2) LAN metadata, where `validate_lan_metadata` (daemon-libp2p/src/lan_metadata.rs) converts a peer's LAN-signed narinfo to raw via `rewrite::to_raw`, and that narinfo takes precedence over upstream.
- This is a known fail-closed limitation: see the `AllowlistRawServe` doc comment in daemon-core/src/rewrite.rs and `scenario_s6_fallback`, and TASK-164 option (c). That doc comment points at task-44, but TASK-44 is now an unrelated MODEL-FIT task; fix the stale reference.
- AC#3 relies on peers happening to decline, so it is live evidence only. AC#1 (the container regression) is the real gate.

2026-12-14: mechanism implemented on branch task-353 (daemon-core/src/raw_fallback.rs, 7847610): raw URL backed by the upstream's decompressed file; peer bounded at 1 s headers / 1 s body idle. Close with TASK-353.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Implemented by TASK-353 (8a02934): a raw URL whose peer declines or is unreachable is served from the upstream's compressed file, decompressed and verified, instead of a 404 (the upstream 404 only remains for a path the upstream lacks - a custom build, which Nix then falls back on). Restart case remains TASK-339.
<!-- SECTION:FINAL_SUMMARY:END -->
