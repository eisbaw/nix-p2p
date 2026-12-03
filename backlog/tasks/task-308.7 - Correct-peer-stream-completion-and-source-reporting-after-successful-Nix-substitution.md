---
id: TASK-308.7
title: >-
  Correct peer-stream completion and source reporting after successful Nix
  substitution
status: To Do
assignee: []
created_date: '2026-10-05 12:05'
updated_date: '2026-10-07 05:18'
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
