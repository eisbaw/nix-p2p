---
id: TASK-376
title: Load the libp2p identity seed from a credential file, not argv/store
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T06:45:00Z'
labels:
  - security
  - nixos
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 P0, DeepSeek V4 Pro #2). nixos/nix-p2p.nix:379-385, 591; daemon-libp2p/src/main.rs:1428-1435: identitySeed is placed literally in ExecStart (world-readable Nix store + /proc cmdline). It is the ed25519 identity (SigningKey::from_bytes) and derives the public-allowlist MAC key, so a local user can impersonate the node and forge allowlist lines.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Module accepts identitySeedFile via LoadCredential; daemon reads --libp2p-identity-seed-file
- [x] #2 Literal identitySeed option deprecated with a warning (rotate)
- [x] #3 Test: the generated unit text contains no seed material
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at bc0fff6 (commit f9decd6). identitySeedFile option -> LoadCredential -> --libp2p-identity-seed-file (one validation surface with the literal form; both flags refused; neither -> stateDir identity unchanged). Literal identitySeed deprecated with a rotation warning; both-set assertion. Eval check: the generated unit text carries no seed bytes with the file form.
<!-- SECTION:FINAL_SUMMARY:END -->
