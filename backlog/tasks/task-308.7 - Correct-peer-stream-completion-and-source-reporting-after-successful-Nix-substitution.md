---
id: TASK-308.7
title: >-
  Correct peer-stream completion and source reporting after successful Nix
  substitution
status: Done
assignee: []
created_date: 2026-10-05 12:05
updated_date: '2026-12-17T02:56:00Z'
labels: []
dependencies: []
parent_task_id: TASK-308
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
On deployed revision 9de0f51, a fresh input-addressed custom output containing 8 MiB of random data was built once on a provider and substituted by two independent consumers using ordinary nix-store --realise with NIX_CONFIG absent and no Nix option overrides. Both Nix realizations succeeded (2034ms and1759ms), skipped builders, and matched provider NAR and payload hashes. The provider logged two complete Bao regeneration/serve exchanges, and consumer routing selected that provider. Nevertheless both consumers logged substitution-aborted with all8389408 NAR bytes and incorrectly labeled the source as the upstream relay. Public narinfo returned404 and the helper had no matching transfer. This is observed misleading completion/provenance reporting, not evidence of a failed Nix import. TASK-308.4 covered HTTP upstream bodies; this peer-stream path remains incorrect.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Add a real multi-node Podman or NixOS VM regression where ordinary Nix realizes a fresh peer-only custom output and requires accurate completion and peer-source evidence.
- [ ] #2 Carry authoritative peer-stream completion and actual selected source through the HTTP/accounting layers; do not infer success solely from declared length or rewrite only the log text.
- [ ] #3 Retain negative coverage for truncated streams, pending verification errors and client disconnects; CI gates pass without weakening signature or provenance checks.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on 2026-10-07 in live measurements: every peer-served NAR in go and php closure realises was logged as `substitution-aborted path=/nar/<h>.nar source=http://127.0.0.1:8083 ... reason=body dropped before completion` while Nix imported the path successfully. scripts/live_overhead.py counts peer hits from exactly these lines until this is fixed; update its `provenance()` when the log changes.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at d02d0de (merge of b8d5ec3) and live-verified end-to-end. AC#2: UpstreamResponse now carries selected source provenance (peer:<64-hex> from PeerFabricNarSource, peer fallback from BoundedRawPeer, None->upstream_label for upstream/hedge wins); NarStreamBody implements authoritative is_end_stream() (not inferred from declared length); server.rs::forward_nar logs daemon: substituted ... source=peer:<64-hex> bytes=<n> duration_ms=<ms>. AC#3: 9 new unit/integration tests verify positive completion and negative truncated/pending-error/disconnect abort accounting with peer source; scripts/live_overhead.py provenance() updated (11/11 tests pass). AC#1: real multi-node Podman regression libp2p-lan-custom-build passed 40/40 checks (177.2s) asserting consumer log emits daemon: substituted ... source=peer:<64-hex> with zero substitution-aborted and zero upstream attribution. All workspace gates green (92 suites / 1381 passed / 7/7 Kani).
<!-- SECTION:FINAL_SUMMARY:END -->
