---
id: TASK-339
title: A raw-rewritten NAR URL is lost on daemon restart
status: Done
assignee: []
created_date: '2026-12-04T10:15:00Z'
updated_date: '2026-12-17T01:21:00Z'
labels:
  - reliability
  - lan-share
dependencies:
  - TASK-310
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found in the TASK-338 review (review-gpt, review-opus; review-argon noted it). When the daemon rewrites a narinfo's transport lines to the raw NAR (rewrite::to_raw), the raw URL token (nar/<narhash>.nar) -> NarHash correlation is recorded only in the in-memory catalog (daemon-core/src/server.rs, respond_narinfo). The narinfo disk cache stores upstream's narinfo verbatim, so after a restart its correlation (narinfo_cache.rs meta_for_token) only knows upstream's compressed token. A warm Nix (narinfo cached for up to 30 days) that asks for the raw URL then gets an uncorrelated UpstreamPath key: the peer source refuses it, and the upstream has no file at that URL, so Nix sees a 404 and falls back to its next substituter. Related: TASK-310 (raw URL forwarded to upstream when a peer transfer fails).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 After a daemon restart, a NAR request for a raw URL the daemon previously handed out is correlated to its NarHash (persisted, or derivable from the URL, which already is the NarHash)
- [ ] #2 Such a request is served by a peer when one is usable, and otherwise not as a Nix-visible 404
- [ ] #3 Test: restart between narinfo and NAR request keeps the raw URL serviceable
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-14 multi-model review re-confirmed this at a48e003 (Astra 6.2 #8): server.rs:220-238,449-473 records rw.url_token only in the in-memory catalog; the disk cache indexes the original compressed token; daemon-core/tests/narinfo_disk_cache.rs:556-618 uses NoRawServe both sides so misses it. Test rewrite -> restart -> NAR-only request.

Cross-model review of task-353 (#7): after a restart raw_fallback's in-memory catalog misses the store path and UpstreamRawNar delegates the synthetic raw URL to the plain upstream -> 404 again. Fix here: fill the catalog from persisted correlation, or carry the store path in the correlation.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at b998c9f (merge of f039977). Raw-rewritten NAR URL correlation is now persisted/recovered across daemon restarts from the narinfo disk cache so a freshly restarted daemon (empty NarCatalog, same NarinfoDiskCache dir) still resolves previously raw-rewritten NAR URLs without returning 404. Bite-proven by new restart-recovery unit tests; full gates including Kani (7/7), fuzz-check, check-proptest, and cargo-test (92 suites, 1364 passed) green.
<!-- SECTION:FINAL_SUMMARY:END -->
